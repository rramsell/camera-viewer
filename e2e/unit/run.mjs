// Runs the unit tests in time zones on both sides of UTC, with and without clock
// changes, all at once.
import { spawn } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const tests = fileURLToPath(new URL('pages.test.mjs', import.meta.url));
const zones = ['UTC', 'America/Los_Angeles', 'Europe/London', 'Australia/Lord_Howe', 'Pacific/Apia', 'Asia/Kathmandu'];
const run = TZ => new Promise(resolve => {
  let out = '';
  const child = spawn(process.execPath, ['--test', '--test-reporter=spec', tests], { env: { ...process.env, TZ } });
  child.stdout.on('data', d => { out += d; });
  child.stderr.on('data', d => { out += d; });
  child.on('exit', code => {
    console.log(`${code ? 'FAILED' : 'passed'} in ${TZ} (${out.match(/tests (\d+)/)?.[1]} tests)`);
    if (code) console.log(out);
    resolve(code);
  });
});
process.exitCode = (await Promise.all(zones.map(run))).some(Boolean) ? 1 : 0;
