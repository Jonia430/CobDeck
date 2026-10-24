#!/usr/bin/env node
/**
 * A deterministic fake coding agent used for demos and screenshots.
 * It speaks just enough of the terminal protocol (OSC 0 title, OSC 7501 state)
 * for Hive's status tracker to show working / waiting / idle transitions.
 */
import readline from 'node:readline';

const args = process.argv.slice(2);
const nameArg = args.indexOf('--name');
const name = nameArg >= 0 ? args[nameArg + 1] : 'claude';

const esc = (code) => `\u001b[${code}m`;
const C = {
  reset: esc(0),
  bold: esc(1),
  dim: esc(90),
  gray: esc('38;5;245'),
  green: esc('38;5;114'),
  blue: esc('38;5;111'),
  cyan: esc('38;5;116'),
  amber: esc('38;5;179'),
  red: esc('38;5;203'),
  lime: esc('38;5;191'),
  accent: esc('38;5;192'),
};

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const write = (text) => process.stdout.write(text);
const line = (text = '') => write(text + '\r\n');

function setTitle(text) {
  write(`\u001b]0;${text}\u0007`);
}
function setState(state, task) {
  write(`\u001b]7501;${JSON.stringify({ state, task })}\u0007`);
}

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity, terminal: false });
let pendingLine = null;
rl.on('line', (input) => {
  if (pendingLine) {
    const resolve = pendingLine;
    pendingLine = null;
    resolve(input);
  }
});
function readLine() {
  return new Promise((resolve) => {
    pendingLine = resolve;
  });
}

let stopped = false;
process.on('SIGINT', () => {
  stopped = true;
  setState('idle', 'interrupted');
  line(`\r\n${C.dim}session interrupted${C.reset}`);
  process.exit(0);
});

async function intro() {
  setTitle(`${name} 路 hive demo`);
  line();
  line(`${C.accent}  鉁?${C.bold}${name}${C.reset}${C.dim}  路  hive demo session${C.reset}`);
  line(`${C.dim}  workspace  ${process.cwd()}${C.reset}`);
  line(`${C.dim}  model      claude-sonnet-4.6  路  simulated${C.reset}`);
  line();
  line(`${C.dim}  This is a scripted demo agent. It exercises status, output and input,${C.reset}`);
  line(`${C.dim}  without calling any model. Replace it with a real CLI in production.${C.reset}`);
  line();
}

async function think(text, ms = 600) {
  setState('working', text);
  write(`${C.dim}  鉁?${text}鈥?{C.reset}\r\n`);
  await sleep(ms);
}

async function tool(kind, body) {
  const color = kind === 'Edit' ? C.amber : kind === 'Bash' ? C.green : C.blue;
  line(`  ${C.dim}鈼?{C.reset} ${color}${kind.padEnd(6)}${C.reset} ${body}`);
  await sleep(280);
}

async function task() {
  setState('working', 'fix responsive login layout');
  line(`${C.lime}鈥?{C.reset} ${C.bold}淇鐧诲綍椤靛湪绐勫睆涓嬬殑甯冨眬婧㈠嚭${C.reset}`);
  line();
  await think('inspecting workspace', 700);
  await tool('Read', 'src/components/Login.tsx');
  await tool('Read', 'src/styles.css');
  await tool('Grep', '"login-card"  路  3 matches');
  await tool('Edit', 'src/components/Login.tsx  路  +12 鈭?');
  line();
  line(`${C.dim}  The card had a fixed 430px width. I changed it to min(430px, calc(100vw - 40px)),${C.reset}`);
  line(`${C.dim}  and made the preset grid collapse to two columns under 640px.${C.reset}`);
  line();
  line(`${C.dim}  鈹屸攢 diff 鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€${C.reset}`);
  line(`${C.green}  + width: min(430px, calc(100vw - 40px));${C.reset}`);
  line(`${C.red}  鈭?width: 430px;${C.reset}`);
  line(`${C.dim}  鈹斺攢鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€${C.reset}`);
  line();
  setState('waiting', 'waiting for approval');
  line(`  ${C.amber}Allow this edit and run pnpm typecheck?${C.reset} ${C.dim}[y/N]${C.reset}`);
  const answer = (await readLine()).trim().toLowerCase();
  if (answer !== 'y' && answer !== 'yes') {
    setState('idle', 'cancelled');
    line(`  ${C.dim}Cancelled. Nothing was written.${C.reset}`);
    return;
  }
  line();
  setState('working', 'running typecheck');
  await tool('Bash', 'pnpm typecheck');
  await sleep(780);
  line(`  ${C.green}鉁?{C.reset} typecheck passed  ${C.dim}(1.8s, 0 errors)${C.reset}`);
  line(`  ${C.green}鉁?{C.reset} 1 file changed  ${C.dim}(+12 鈭?)${C.reset}`);
  line();
  setState('idle', 'waiting for next task');
}

async function promptLoop() {
  for (;;) {
    if (stopped) return;
    setState('idle', 'waiting for next task');
    write(`\r\n${C.lime}鈥?{C.reset} `);
    const input = (await readLine()).trim();
    if (!input) continue;
    if (input === '/exit' || input === 'exit') {
      line(`${C.dim}bye${C.reset}`);
      process.exit(0);
    }
    setState('working', input.slice(0, 80));
    line();
    await think('thinking', 650);
    line(`  ${C.dim}鈼?{C.reset} ${C.blue}Plan  ${C.reset}鏀跺埌锛?{input}`);
    await sleep(450);
    line(`  ${C.dim}鈼?{C.reset} ${C.green}Bash  ${C.reset}echo "demo-only, no command executed"`);
    await sleep(400);
    line(`  ${C.green}鉁?{C.reset} done  ${C.dim}(simulated)${C.reset}`);
    line();
  }
}

async function main() {
  await intro();
  await task();
  await promptLoop();
}

main().catch((error) => {
  console.error(error);
  process.exit(1);
});

