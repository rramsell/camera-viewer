import { spawnSync } from 'node:child_process';
const cli = new URL('node_modules/@playwright/test/cli.js', import.meta.url).pathname.replace(/^\/(\w:)/, '$1');
const { status } = spawnSync(process.execPath, [cli, 'test', ...process.argv.slice(2)], { stdio: 'inherit', env: { ...process.env, SHOTS: '1' } });
process.exitCode = status;
