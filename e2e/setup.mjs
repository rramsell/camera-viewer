// Runs once before the browser tests: builds the test server and draws a synthetic
// scene for each camera. No real footage is ever involved.
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, renameSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';

const here = path.dirname(fileURLToPath(import.meta.url));
export const media = path.join(here, '.media');

const ffmpeg = args => execFileSync('ffmpeg', ['-v', 'error', '-y', ...args], { stdio: 'inherit' });

// Sky, ground, building, door or window, and something that moves across.
const scenes = {
  1: ['0x8fa7b8', '0x5d6b5a', '0xb9a58c', '0x5a3d2b', '0x2f4858'],
  2: ['0xa9b8bf', '0x55585c', '0x8c8f94', '0x3f444a', '0xb5483a'],
  3: ['0x9db7a5', '0x4c6b45', '0x7a6a55', '0x46382a', '0xd9c27a'],
  4: ['0x3a4048', '0x26292e', '0x545a63', '0x2c3036', '0x8f9aa6'],
};

function draw(cam, [sky, ground, wall, door, mover]) {
  const h264 = path.join(media, `${cam}.h264`);
  if (existsSync(h264)) return;
  const filter = [
    `color=${sky}:s=1280x720:r=15:d=8[bg]`,
    `color=${mover}:s=70x150:r=15:d=8[who]`,
    `[bg]drawbox=0:430:1280:290:${ground}:fill,drawbox=${120 * cam}:170:480:300:${wall}:fill,`
      + `drawbox=${120 * cam + 300}:300:100:170:${door}:fill,drawbox=${120 * cam + 70}:230:130:90:${sky}@0.8:fill,`
      + `drawbox=0:560:1280:26:${wall}@0.5:fill[scene]`,
    `[scene][who]overlay=x='mod(t*170,1350)-70':y=420,noise=alls=4:allf=t,format=yuv420p[out]`,
  ].join(';');
  const from = ['-filter_complex', filter, '-map', '[out]', '-t', '8'];
  const codec = ['-c:v', 'libx264', '-preset', 'veryfast', '-b:v', '1500k', '-bf', '0', '-g', '15',
    '-keyint_min', '15', '-sc_threshold', '0', '-x264-params', 'aud=1:repeat-headers=1:slices=1'];
  const mp4 = path.join(media, `${cam}.mp4`);
  ffmpeg([...from, ...codec, mp4]);
  ffmpeg(['-i', mp4, '-frames:v', '1', '-vf', 'scale=640:-2', '-q:v', '4', path.join(media, `${cam}.jpg`)]);
  ffmpeg(['-i', mp4, '-c', 'copy', '-bsf:v', 'h264_mp4toannexb', '-f', 'h264', `${h264}.tmp`]);
  renameSync(`${h264}.tmp`, h264);
}

export default function setup() {
  mkdirSync(media, { recursive: true });
  for (const [cam, colours] of Object.entries(scenes)) draw(Number(cam), colours);
  execFileSync('cargo', ['build', '--quiet', '--example', 'fake_proton'], { cwd: path.dirname(here), stdio: 'inherit' });
  const out = execFileSync('cargo', ['test', '--no-run', '--message-format=json'],
    { cwd: path.dirname(here), maxBuffer: 1 << 28, stdio: ['ignore', 'pipe', 'ignore'] }).toString();
  const built = out.split('\n').filter(l => l.includes('"executable":"')).map(l => JSON.parse(l));
  process.env.E2E_SERVER = built.find(b => b.target.name === 'camera-viewer' && b.profile.test).executable;
}
