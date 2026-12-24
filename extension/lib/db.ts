import type { QueueItem, TransientJob, TransientJobItem } from './types';

const DB_NAME = 'sambig2-pdf-db';
const DB_VERSION = 1;
const STORE_QUEUE = 'queue';
const STORE_TRANSIENT = 'transient_jobs';
const INDEX_ORDER = 'by_order';

function openDb(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const req = indexedDB.open(DB_NAME, DB_VERSION);

    req.onupgradeneeded = () => {
      const db = req.result;
      if (!db.objectStoreNames.contains(STORE_QUEUE)) {
        const queueStore = db.createObjectStore(STORE_QUEUE, { keyPath: 'id' });
        queueStore.createIndex(INDEX_ORDER, 'order', { unique: false });
      }
      if (!db.objectStoreNames.contains(STORE_TRANSIENT)) {
        db.createObjectStore(STORE_TRANSIENT, { keyPath: 'jobId' });
      }
    };

    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error ?? new Error('Failed to open IndexedDB'));
  });
}

function txDone(tx: IDBTransaction): Promise<void> {
  return new Promise((resolve, reject) => {
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error ?? new Error('IndexedDB transaction failed'));
    tx.onabort = () => reject(tx.error ?? new Error('IndexedDB transaction aborted'));
  });
}

function reqPromise<T>(req: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error ?? new Error('IndexedDB request failed'));
  });
}

export async function listQueue(): Promise<QueueItem[]> {
  const db = await openDb();
  try {
    const tx = db.transaction(STORE_QUEUE, 'readonly');
    const store = tx.objectStore(STORE_QUEUE);
    const all = await reqPromise(store.getAll() as IDBRequest<QueueItem[]>);
    await txDone(tx);
    all.sort((a, b) => a.order - b.order || a.addedAt - b.addedAt);
    return all;
  } finally {
    db.close();
  }
}

export async function countQueue(): Promise<number> {
  const db = await openDb();
  try {
    const tx = db.transaction(STORE_QUEUE, 'readonly');
    const store = tx.objectStore(STORE_QUEUE);
    const count = await reqPromise(store.count());
    await txDone(tx);
    return count;
  } finally {
    db.close();
  }
}

export interface NewQueueInput {
  blob: Blob;
  filename: string;
  sourceUrl: string;
}

export async function enqueueItems(inputs: NewQueueInput[]): Promise<QueueItem[]> {
  if (inputs.length === 0) {
    return [];
  }

  const db = await openDb();
  try {
    const tx = db.transaction(STORE_QUEUE, 'readwrite');
    const store = tx.objectStore(STORE_QUEUE);
    const index = store.index(INDEX_ORDER);

    const maxOrder = await new Promise<number>((resolve, reject) => {
      const cursorReq = index.openCursor(null, 'prev');
      cursorReq.onsuccess = () => {
        const cursor = cursorReq.result;
        if (!cursor) {
          resolve(-1);
          return;
        }
        const item = cursor.value as QueueItem;
        resolve(typeof item.order === 'number' ? item.order : -1);
      };
      cursorReq.onerror = () => reject(cursorReq.error ?? new Error('Failed to read queue order'));
    });

    const now = Date.now();
    const added: QueueItem[] = inputs.map((input, idx) => {
      const item: QueueItem = {
        id: crypto.randomUUID(),
        order: maxOrder + 1 + idx,
        blob: input.blob,
        filename: input.filename,
        sourceUrl: input.sourceUrl,
        addedAt: now,
      };
      store.put(item);
      return item;
    });

    await txDone(tx);
    return added;
  } finally {
    db.close();
  }
}

export async function removeQueueItem(id: string): Promise<void> {
  const db = await openDb();
  try {
    const tx = db.transaction(STORE_QUEUE, 'readwrite');
    const store = tx.objectStore(STORE_QUEUE);
    store.delete(id);
    await txDone(tx);
  } finally {
    db.close();
  }
}

export async function reorderQueue(orderedIds: string[]): Promise<void> {
  const db = await openDb();
  try {
    const tx = db.transaction(STORE_QUEUE, 'readwrite');
    const store = tx.objectStore(STORE_QUEUE);
    const items = await reqPromise(store.getAll() as IDBRequest<QueueItem[]>);
    const rank = new Map<string, number>();
    orderedIds.forEach((id, idx) => rank.set(id, idx));

    let nextTail = orderedIds.length;
    items.sort((a, b) => {
      const ra = rank.get(a.id);
      const rb = rank.get(b.id);
      if (ra !== undefined && rb !== undefined) return ra - rb;
      if (ra !== undefined) return -1;
      if (rb !== undefined) return 1;
      return a.order - b.order || a.addedAt - b.addedAt;
    });

    for (const item of items) {
      const assigned = rank.get(item.id);
      item.order = assigned !== undefined ? assigned : nextTail++;
      store.put(item);
    }

    await txDone(tx);
  } finally {
    db.close();
  }
}

export async function clearQueue(): Promise<void> {
  const db = await openDb();
  try {
    const tx = db.transaction(STORE_QUEUE, 'readwrite');
    tx.objectStore(STORE_QUEUE).clear();
    await txDone(tx);
  } finally {
    db.close();
  }
}

export async function putTransientJob(jobId: string, items: TransientJobItem[]): Promise<void> {
  const db = await openDb();
  try {
    const tx = db.transaction(STORE_TRANSIENT, 'readwrite');
    const job: TransientJob = {
      jobId,
      items,
      createdAt: Date.now(),
    };
    tx.objectStore(STORE_TRANSIENT).put(job);
    await txDone(tx);
  } finally {
    db.close();
  }
}

export async function getTransientJob(jobId: string): Promise<TransientJob | undefined> {
  const db = await openDb();
  try {
    const tx = db.transaction(STORE_TRANSIENT, 'readonly');
    const res = await reqPromise(
      tx.objectStore(STORE_TRANSIENT).get(jobId) as IDBRequest<TransientJob | undefined>,
    );
    await txDone(tx);
    return res;
  } finally {
    db.close();
  }
}

export async function deleteTransientJob(jobId: string): Promise<void> {
  const db = await openDb();
  try {
    const tx = db.transaction(STORE_TRANSIENT, 'readwrite');
    tx.objectStore(STORE_TRANSIENT).delete(jobId);
    await txDone(tx);
  } finally {
    db.close();
  }
}

export async function clearAllTransientJobs(): Promise<void> {
  const db = await openDb();
  try {
    const tx = db.transaction(STORE_TRANSIENT, 'readwrite');
    tx.objectStore(STORE_TRANSIENT).clear();
    await txDone(tx);
  } finally {
    db.close();
  }
}

export async function pruneStaleTransientJobs(maxAgeMs: number): Promise<number> {
  const db = await openDb();
  try {
    const tx = db.transaction(STORE_TRANSIENT, 'readwrite');
    const store = tx.objectStore(STORE_TRANSIENT);
    const cutoff = Date.now() - Math.max(0, maxAgeMs);
    let deleted = 0;

    await new Promise<void>((resolve, reject) => {
      const req = store.openCursor();
      req.onsuccess = () => {
        const cursor = req.result;
        if (!cursor) {
          resolve();
          return;
        }
        const job = cursor.value as Partial<TransientJob>;
        if (typeof job.createdAt !== 'number' || job.createdAt < cutoff) {
          cursor.delete();
          deleted += 1;
        }
        cursor.continue();
      };
      req.onerror = () => reject(req.error ?? new Error('Failed to scan transient jobs'));
    });

    await txDone(tx);
    return deleted;
  } finally {
    db.close();
  }
}
