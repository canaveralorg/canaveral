#!/usr/bin/env node
// Prepares a clone: installs the checker dependencies and the Git hooks.
import { spawnSync } from 'node:child_process';
import { existsSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { resolve } from 'node:path';

const ROOT = fileURLToPath(new URL('../', import.meta.url));

function npm(...args) {
  const result = spawnSync('npm', args, { cwd: ROOT, stdio: 'inherit', shell: process.platform === 'win32' });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(`npm failed (${result.status ?? result.signal}).`);
}

try {
  if (process.argv[2] !== 'install') throw new Error('Usage: node script/tasks.mjs install');
  npm('--prefix', 'script/core', 'ci', '--ignore-scripts');
  if (existsSync(resolve(ROOT, '.git'))) npm('run', 'hooks');
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
}
