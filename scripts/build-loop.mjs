#!/usr/bin/env node
/** Emits a steady stream of build output so the Agent list shows a live status. */
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const modules = [
  'crates/protocol/src/frame.rs',
  'server/api.ts',
  'server/sessions.ts',
  'src/components/TerminalPane.tsx',
  'src/store.ts',
  'src/styles.css',
];
const dim = '\u001b[90m';
const green = '\u001b[38;5;114m';
const cyan = '\u001b[38;5;116m';
const amber = '\u001b[38;5;179m';
const reset = '\u001b[0m';

process.stdout.write(`\u001b]0;build · hive\u0007`);
process.stdout.write(`\u001b]7501;${JSON.stringify({ state: 'working', task: 'watching workspace build' })}\u0007`);
console.log(`${cyan}watch${reset} ${dim}· incremental build loop${reset}`);
console.log(`${dim}press Ctrl+C to stop${reset}\n`);

let i = 0;
for (;;) {
  const file = modules[i % modules.length];
  const ms = 120 + ((i * 37) % 260);
  console.log(`${green}✓${reset} ${file} ${dim}${ms}ms${reset}`);
  if (i % 7 === 6) {
    console.log(`${amber}↻${reset} ${dim}rebuilding 2 modules${reset}`);
  }
  i += 1;
  await sleep(1400);
}
