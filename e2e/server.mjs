// Starts one test server, and talks to it over its standard input and output.
import { spawn } from 'node:child_process';
import { createInterface } from 'node:readline';
import { media } from './setup.mjs';

export async function startServer(names, uploader = true) {
  const child = spawn(process.env.E2E_SERVER, ['e2e_server', '--ignored', '--nocapture', '--exact', 'e2e::e2e_server'], {
    env: { ...process.env, E2E_MEDIA: media, E2E_NAMES: names, ...(uploader ? {} : { E2E_NO_UPLOADER: '1' }) },
    stdio: ['pipe', 'pipe', 'pipe'],
  });
  const gone = new Promise(resolve => child.once('exit', resolve));
  const waiting = [];
  let log = '';
  child.stderr.on('data', d => { log += d; });
  createInterface({ input: child.stdout }).on('line', line => {
    if (line.startsWith('{')) waiting.shift()?.(JSON.parse(line));
    else log += line + '\n';
  });
  const answer = () => new Promise((resolve, reject) => {
    waiting.push(resolve);
    setTimeout(() => reject(new Error('the test server did not answer:\n' + log)), 15_000).unref();
  });
  const { port, password } = await answer();
  return {
    url: `https://127.0.0.1:${port}`,
    password,
    log: () => log,
    tell(command = {}) {
      const done = answer();
      child.stdin.write(JSON.stringify(command) + '\n');
      return done;
    },
    /** Ends the server, and with it every connection. */
    async stop() {
      child.stdin.write('{"stop":true}\n');
      await gone;
    },
    async close() {
      child.stdin.end();
      setTimeout(() => child.kill(), 3000).unref();
      await gone;
    },
  };
}
