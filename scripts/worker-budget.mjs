#!/usr/bin/env node
// Print the number of parallel workers permitted by the host and an optional user cap.
import {availableParallelism} from 'node:os';

const cores = availableParallelism();
const requested = Number(process.argv[2] ?? cores);
if (!Number.isSafeInteger(requested) || requested < 1) {
  console.error('Expected a positive integer worker cap');
  process.exit(2);
}
const workers = Math.min(cores, requested);
console.log(workers);
