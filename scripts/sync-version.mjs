#!/usr/bin/env node
// Synchronizes and verifies version numbers from the single source of truth:
// Cargo.toml [workspace.package].version -> extension/package.json -> extension/wxt.config.ts.

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(SCRIPT_DIR, '..');
const CARGO_TOML_PATH = path.join(REPO_ROOT, 'Cargo.toml');
const EXT_PKG_PATH = path.join(REPO_ROOT, 'extension', 'package.json');
const WXT_CONFIG_PATH = path.join(REPO_ROOT, 'extension', 'wxt.config.ts');

function usage() {
  console.error('Usage: ./scripts/sync-version.mjs [--sync | --check | --print]');
}

function readWorkspaceVersion() {
  const toml = fs.readFileSync(CARGO_TOML_PATH, 'utf8');
  let inWorkspacePackage = false;
  for (const rawLine of toml.split(/\r?\n/)) {
    const line = rawLine.replace(/#.*$/, '').trim();
    if (line.length === 0) {
      continue;
    }
    if (line.startsWith('[')) {
      inWorkspacePackage = line === '[workspace.package]';
      continue;
    }
    if (!inWorkspacePackage) {
      continue;
    }
    const match = /^version\s*=\s*"([^"]+)"\s*$/.exec(line);
    if (match) {
      const version = match[1];
      if (!/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/.test(version)) {
        throw new Error(`Invalid Cargo.toml [workspace.package].version: ${version}`);
      }
      return version;
    }
  }
  throw new Error('Could not find [workspace.package].version in Cargo.toml');
}

function checkWxtConfig() {
  const src = fs.readFileSync(WXT_CONFIG_PATH, 'utf8');
  const hardcoded = /\bversion\s*:\s*['"][0-9]+\.[0-9]+[^'"]*['"]/.exec(src);
  if (hardcoded) {
    throw new Error(
      `extension/wxt.config.ts contains a hardcoded version literal (${hardcoded[0]}); read it from package.json instead`,
    );
  }
}

const args = process.argv.slice(2);
if (args.length > 1) {
  usage();
  process.exit(2);
}

const mode = args[0] ?? '--sync';
if (!['--sync', '--check', '--print', '-h', '--help'].includes(mode)) {
  usage();
  process.exit(2);
}
if (mode === '-h' || mode === '--help') {
  usage();
  process.exit(0);
}

const workspaceVersion = readWorkspaceVersion();

if (mode === '--print') {
  process.stdout.write(`${workspaceVersion}\n`);
  process.exit(0);
}

checkWxtConfig();

const pkgRaw = fs.readFileSync(EXT_PKG_PATH, 'utf8');
const pkg = JSON.parse(pkgRaw);
if (typeof pkg.version !== 'string') {
  throw new Error('extension/package.json is missing a string "version" field');
}

if (mode === '--check') {
  if (pkg.version !== workspaceVersion) {
    console.error(
      `error: version mismatch: Cargo.toml has ${workspaceVersion}, extension/package.json has ${pkg.version}`,
    );
    console.error('Run `./scripts/sync-version.mjs` to synchronize versions.');
    process.exit(1);
  }
  console.log(`[version] synchronized at ${workspaceVersion}`);
  process.exit(0);
}

if (pkg.version === workspaceVersion) {
  console.log(`[version] already synchronized at ${workspaceVersion}`);
  process.exit(0);
}

pkg.version = workspaceVersion;
fs.writeFileSync(EXT_PKG_PATH, `${JSON.stringify(pkg, null, 2)}\n`, 'utf8');
console.log(`[version] updated extension/package.json -> ${workspaceVersion}`);
