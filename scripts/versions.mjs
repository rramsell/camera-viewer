// Compares the programs that the Dockerfile downloads by version with what their makers
// offer now. Dependabot does not know about these. Run with `just versions`.
import { readFileSync } from 'node:fs';

const dockerfile = readFileSync(new URL('../Dockerfile', import.meta.url), 'utf8');

function pinned(name) {
  const version = dockerfile.match(new RegExp(`^ARG ${name}=(\\d+(?:\\.\\d+)+)$`, 'm'))?.[1];
  if (!version) throw new Error(`the Dockerfile has no ${name}`);
  return version;
}

async function get(url) {
  const reply = await fetch(url, { signal: AbortSignal.timeout(30_000) });
  if (!reply.ok) throw new Error(`${url} answered ${reply.status}`);
  return reply.text();
}

const byVersion = (a, b) => a.localeCompare(b, 'en', { numeric: true });

/** The newest one with the same first two numbers, which gets fixes but nothing new. */
async function ffmpeg(ours) {
  const branch = ours.split('.').slice(0, 2).join('.');
  const list = await get('https://ffmpeg.org/releases/');
  const all = [...list.matchAll(/ffmpeg-(\d+(?:\.\d+)+)\.tar\.xz"/g)].map(m => m[1]);
  return all.filter(v => v === branch || v.startsWith(`${branch}.`)).sort(byVersion).at(-1);
}

async function protonDrive() {
  const { Releases } = JSON.parse(await get('https://proton.me/download/drive/cli/version.json'));
  return Releases.filter(r => r.CategoryName === 'Stable').map(r => r.Version).sort(byVersion).at(-1);
}

let old = false;
for (const [what, name, newest] of [
  ['ffmpeg', 'FFMPEG_VERSION', ffmpeg],
  ['proton-drive', 'PROTON_DRIVE_VERSION', protonDrive],
]) {
  const ours = pinned(name), theirs = await newest(ours);
  if (!theirs) throw new Error(`found no version of ${what}`);
  const behind = byVersion(ours, theirs) < 0;
  old ||= behind;
  console.log(`${what} ${ours}: ${behind ? `${theirs} is out, so change ${name} and its checksum in the Dockerfile` : 'up to date'}`);
}
process.exitCode = old ? 1 : 0;
