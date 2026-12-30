// SPDX-License-Identifier: AGPL-3.0-only
// Stands in for node:child_process: the test must never press keys or change
// the volume on the computer it runs on.
import { EventEmitter } from 'node:events';

export const spawned = [];

export function spawn(command, args) {
  spawned.push([command, ...args]);
  const child = Object.assign(new EventEmitter(), { stdout: new EventEmitter(), stderr: new EventEmitter(), kill() {} });
  process.nextTick(() => child.emit('exit', 0, null));
  return child;
}

const refuse = () => {
  throw new Error('The test starts no programs.');
};
export { refuse as execFile, refuse as execFileSync, refuse as fork, refuse as spawnSync };
