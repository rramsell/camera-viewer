// Builds the real images under names of their own and runs whole saves through them, with
// a fake DVR and a fake Proton. Then looks for what must not be there: video on a volume,
// secrets where they do not belong, and ways to reach the uploader.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import https from 'node:https';
import { connect, createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../..', import.meta.url));
const here = 'e2e/containers';
const token = randomBytes(32).toString('hex'), password = randomBytes(12).toString('hex');
const temp = mkdtempSync(join(tmpdir(), 'cv-containers-'));
const envFile = join(temp, 'test.env');
writeFileSync(envFile, `UPLOADER_TOKEN=${token}\nTEST_UI_PASSWORD=${password}\n`);
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

/** Runs docker. Returns its output, or with `fails` whatever it says. */
function docker(args, { input, fails } = {}) {
  return new Promise((resolve, reject) => {
    const child = spawn('docker', args, { cwd: root, env: { ...process.env, MSYS_NO_PATHCONV: '1' } });
    let out = '';
    child.stdout.on('data', d => { out += d; });
    child.stderr.on('data', d => { out += d; });
    child.on('exit', code => (code && !fails ? reject(new Error(`docker ${args.join(' ')}\n${out}`)) : resolve(out)));
    child.stdin.end(input);
  });
}
const compose = (...args) => docker(['compose', '-p', 'cv-test', '--env-file', envFile, '-f', 'compose.yaml', '-f', `${here}/compose.yaml`, ...args]);
const step = async (what, work) => {
  const started = Date.now();
  const result = await work();
  console.log(`ok  ${what} (${((Date.now() - started) / 1000).toFixed(1)} s)`);
  return result;
};
const until = async (what, test) => {
  for (let i = 0; i < 200; i++) { const r = await test(); if (r) return r; await sleep(100); }
  throw new Error(`waited too long: ${what}`);
};

let port, cookie;
const ask = (method, path, body, type = 'application/json') => new Promise((resolve, reject) => {
  const origin = `https://127.0.0.1:${port}`;
  const request = https.request(origin + path, { method, rejectUnauthorized: false, headers: { origin, cookie: cookie ?? '', 'content-type': type } }, reply => {
    let text = '';
    reply.on('data', d => { text += d; });
    reply.on('end', () => resolve({ status: reply.statusCode, headers: reply.headers, text }));
  });
  request.on('error', reject);
  request.end(body);
});
async function findPort() {
  port = (await docker(['port', 'cv-test-viewer', '47654'])).trim().split(':').pop();
  await until('the viewer answers', () => ask('GET', '/healthz').then(r => r.status === 200, () => false));
}
async function save(start, end) {
  const r = await ask('POST', '/api/saves', JSON.stringify({ camera: 1, start: `2026-12-10T${start}`, end: `2026-12-10T${end}` }));
  assert.equal(r.status, 200, r.text);
  return JSON.parse(r.text).id;
}
const job = async id => JSON.parse((await ask('GET', '/api/saves')).text).saves.find(j => j.id === id);
const reaches = (id, state) => until(`${id} is ${state}`, async () => { const j = await job(id); return j.state === state && j; });
const drive = async () => JSON.parse(await docker(['exec', 'cv-test-uploader', 'cat', '/session/proton/fake.json'], { fails: true }).then(t => (t.startsWith('{') ? t : '{}')));
/** How the next uploads go wrong. Takes the fake's lock, or a change could be lost. */
async function behave(uploads) {
  const inside = script => docker(['exec', '-i', 'cv-test-uploader', 'sh', '-c', script[0]], { input: script[1] });
  await inside(['until mkdir /session/proton/fake.lock 2>/dev/null; do sleep 0.02; done']);
  await inside(['cat > /session/proton/fake.json && rmdir /session/proton/fake.lock', JSON.stringify({ ...await drive(), uploads })]);
}

/** Files on both volumes and in the spool that have the marks of MP4 or H.264. */
async function noVideo() {
  const marks = 'ftyp|moov|mdat|\\x00\\x00\\x01[\\x67\\x65\\x61\\x41]';
  const script = `ls -R /a /b | wc -l; LC_ALL=C grep -rlaP '${marks}' /a /b || echo none`;
  const found = await docker(['run', '--rm', '--network', 'none', '--entrypoint', 'sh', '-v', 'cv-test_data:/a:ro', '-v', 'cv-test_proton:/b:ro', 'cv-test-dvr', '-c', script]);
  assert.match(found, /^\d+\nnone\n$/, 'video on a volume');
  for (const name of ['cv-test-uploader', 'cv-test-viewer']) assert.equal(await docker(['exec', name, 'ls', '-A', '/spool']), '', 'the spool is empty');
}

async function clear() {
  await compose('--profile', '*', 'down', '-v', '--timeout', '3').catch(e => console.log(String(e)));
}

async function main() {
  await clear();
  await step('build the images', async () => {
    for (const target of ['viewer', 'uploader', 'proxy']) await docker(['build', '--quiet', '--target', target, '-t', `cv-test-${target}`, '.']);
    const fakes = ['build', '--quiet', '-f', `${here}/Dockerfile`, '--build-arg', 'UPLOADER=cv-test-uploader'];
    await docker([...fakes, '--target', 'dvr', '-t', 'cv-test-dvr', '.']);
    await docker([...fakes, '--target', 'uploader', '-t', 'cv-test-uploader-fake', '.']);
  });
  await step('a wrong checksum stops the build', async () => {
    const out = await docker(['build', '--target', 'proton', '--build-arg', `PROTON_DRIVE_SHA512_AMD64=${'0'.repeat(128)}`, '--build-arg', `PROTON_DRIVE_SHA512_ARM64=${'0'.repeat(128)}`, '.'], { fails: true });
    assert.match(out, /computed checksum did NOT match/);
  });

  await step('the real tool finds its store, and is signed out', async () => {
    const run = ['run', '-d', '--name', 'cv-test-real', '--network', 'none', '--read-only', '--cap-drop', 'ALL', '--security-opt', 'no-new-privileges:true', '--init',
      '--tmpfs', '/session:uid=10001,gid=10001,mode=0700', '--tmpfs', '/spool:uid=10001,gid=10001,mode=0700', '--tmpfs', '/tmp', '-e', `UPLOADER_TOKEN=${token}`, 'cv-test-uploader'];
    try {
      await docker(run);
      await until('it is ready', async () => (await docker(['logs', 'cv-test-real'])).includes('uploader ready'));
      const out = await docker(['exec', 'cv-test-real', 'proton-drive', 'filesystem', 'info', '--json', '/my-files'], { fails: true });
      assert.equal(out.trim(), 'You need to login first');
      const version = await docker(['exec', 'cv-test-real', 'proton-drive', '--version']);
      assert.match(version, /cli-drive@0\.9\.0/);
    } finally {
      await docker(['rm', '-f', 'cv-test-real'], { fails: true });
    }
  });

  await step('start', async () => {
    await compose('up', '-d', '--no-build', 'dvr', 'viewer', 'uploader', 'proxy');
    await findPort();
    const r = await ask('POST', '/login', `password=${password}&remember=on`, 'application/x-www-form-urlencoded');
    assert.equal(r.status, 303);
    cookie = r.headers['set-cookie'][0].split(';')[0];
    await until('the uploader is ready', async () => (await compose('logs', 'uploader')).includes('uploader ready'));
  });

  await step('a recording is saved', async () => {
    const id = await save('08:00:00', '08:00:20');
    const { files } = await reaches(id, 'saved');
    assert.deepEqual(files, [`2026-12-10_08-00-00_Front-door_${id}.mp4`]);
    assert.equal((await drive()).files[files[0]].frames, 300);
    await noVideo();
  });

  await step('the uploader is killed while uploading', async () => {
    await behave(['hang']);
    const id = await save('09:30:00', '09:30:20');
    await reaches(id, 'uploading');
    await until('the tool runs', async () => (await drive()).uploads.length === 0);
    await docker(['kill', 'cv-test-uploader']);
    assert.equal((await reaches(id, 'retrying')).error, 'uploader');
    await docker(['start', 'cv-test-uploader']);
    await until('it is back', async () => (await compose('logs', 'uploader')).split('uploader ready').length === 3);
    await noVideo();
    assert.equal((await ask('POST', `/api/saves/${id}/retry`)).status, 200);
    await reaches(id, 'saved');
  });

  await step('the viewer is killed while uploading', async () => {
    await behave(['hang']);
    const id = await save('09:30:20', '09:30:40');
    await reaches(id, 'uploading');
    await docker(['kill', 'cv-test-viewer']);
    await until('the spool is empty', async () => await docker(['exec', 'cv-test-uploader', 'ls', '-A', '/spool']) === '');
    await docker(['start', 'cv-test-viewer']);
    await findPort();
    await reaches(id, 'saved');
    assert.equal(Object.keys((await drive()).files).length, 3);
    assert.equal((await drive()).leaks, undefined);
    await noVideo();
  });

  await step('each container has only its own secrets, and nothing it holds can get to a disk', async () => {
    const all = ['cv-test-viewer', 'cv-test-uploader', 'cv-test-proxy'];
    const [viewer, uploader, proxy] = JSON.parse(await docker(['inspect', ...all]));
    const text = JSON.stringify(uploader);
    for (const secret of [password, 'invented-password', 'DVR_', 'UI_PASSWORD']) assert.ok(!text.includes(secret), 'in the uploader');
    assert.ok(!viewer.Mounts.some(m => m.Name === 'cv-test_proton'), 'the viewer has no session');
    assert.ok(!uploader.Mounts.some(m => m.Name === 'cv-test_data'));
    for (const secret of [token, password, 'invented-password']) assert.ok(!JSON.stringify(proxy).includes(secret), 'in the proxy');
    assert.deepEqual(proxy.Mounts, [], 'the proxy keeps nothing');
    for (const { Name, HostConfig: h, Config: c } of [viewer, uploader, proxy]) {
      assert.deepEqual([h.ReadonlyRootfs, h.CapDrop, h.SecurityOpt, c.User], [true, ['ALL'], ['no-new-privileges:true'], '10001:10001'], Name);
      assert.ok(h.Memory > 0 && h.Memory === h.MemorySwap, `${Name} is never swapped to disk`);
      assert.deepEqual(h.Ulimits, [{ Name: 'core', Hard: 1, Soft: 1 }], `${Name} leaves no crash dump`);
    }
    // What the programs in them really got, and what `just proton-login` gets.
    for (const name of all) for (const pid of [1, 'self']) assert.match(await docker(['exec', name, 'cat', `/proc/${pid}/limits`]), /^Max core file size +1 +1 +bytes/m);
    for (const name of ['cv-test-viewer', 'cv-test-uploader']) assert.match(await docker(['exec', name, 'grep', ' /spool ', '/proc/mounts']), /^tmpfs \/spool tmpfs /);
    for (const name of all) assert.equal((await docker(['diff', name])).replace(/^(C \/(run|dev|session|spool|tmp|data|usr|usr\/sbin)?|A \/usr\/sbin\/docker-init)\n/gm, ''), '', 'the image is unchanged');
  });

  await step('no secret is in any log', async () => {
    const logs = await compose('logs');
    assert.ok(logs.includes('saved'));
    for (const secret of [token, password, 'invented-password', cookie.split('=')[1], '://example']) assert.ok(!logs.includes(secret));
  });

  await step('only the viewer reaches the uploader, and only with the token', async () => {
    const [{ NetworkSettings: { Ports, Networks } }] = JSON.parse(await docker(['inspect', 'cv-test-uploader']));
    assert.deepEqual(Object.values(Ports).filter(Boolean), [], 'no port is published');
    const refused = host => new Promise(resolve => {
      const socket = connect({ host, port: 47655, timeout: 2000 }, () => { socket.destroy(); resolve(false); });
      for (const e of ['error', 'timeout']) socket.on(e, () => { socket.destroy(); resolve(true); });
    });
    const addresses = Object.values(Networks).map(n => n.IPAddress);
    for (const host of ['127.0.0.1', ...addresses]) assert.ok(await refused(host), `the host reaches ${host}`);
    // From a container on the viewer's other network, by name and by address.
    const get = (net, host) => docker(['run', '--rm', '--network', net, '--entrypoint', 'bash', 'cv-test-dvr', '-c',
      `timeout 2 bash -c 'exec 3<>/dev/tcp/${host}/47655; printf "GET /status HTTP/1.0\\r\\n\\r\\n" >&3; head -1 <&3' 2>/dev/null || echo unreachable`]);
    for (const host of ['uploader', ...addresses]) assert.equal((await get('cv-test_default', host)).trim(), 'unreachable');
    assert.match(await get('cv-test_uploads', 'uploader'), /401 Unauthorized/);
  });

  await step('the uploader does not reach the Docker host, and does not start where it could', async () => {
    // On all addresses of the machine that Docker runs on. With Docker Desktop that is not
    // this computer but the virtual machine in it.
    const serve = 'use IO::Socket::INET; $| = 1; my $s = IO::Socket::INET->new(Listen => 9, LocalAddr => "0.0.0.0") or die; print $s->sockport, "\\n"; while (my $c = $s->accept) { close $c }';
    const net = 'cv-test-open', near = 'cv-test-near', host = 'cv-test-host';
    const inside = (name, script) => docker(['exec', name, 'bash', '-c', script]);
    const opens = (name, address, port) => inside(name, `timeout 3 bash -c 'exec 3<>/dev/tcp/${address}/${port}' 2>/dev/null && echo open || echo closed`).then(t => t.trim());
    try {
      await docker(['run', '-d', '--name', host, '--network', 'host', '--init', '--entrypoint', 'perl', 'cv-test-dvr', '-e', serve]);
      const port = await until('the host listens', async () => (await docker(['logs', host])).trim());
      const addresses = (await inside(host, 'hostname -I')).split(/\s+/).filter(a => a.includes('.'));
      const gateway = (await docker(['network', 'inspect', 'cv-test_default', '-f', '{{(index .IPAM.Config 0).Gateway}}'])).trim();
      assert.ok(addresses.includes(gateway));
      assert.equal(await opens('cv-test-dvr-1', gateway, port), 'open', 'an ordinary network does lead there');
      const found = await Promise.all(addresses.map(a => opens('cv-test-uploader', a, port)));
      assert.deepEqual(addresses.filter((_, n) => found[n] === 'open'), [], 'the uploader reaches the Docker host');
      assert.match(await inside('cv-test-uploader', 'cat /proc/net/if_inet6 2>/dev/null; echo'), /^(\S+ +\S+ \S+ \S+ \S+ +lo\n)*\n$/, 'nor by IPv6');

      // As with an older Docker, or on a network that was made without the setting.
      await docker(['network', 'create', '--internal', net]);
      await docker(['run', '-d', '--name', near, '--network', net, '--read-only', '--tmpfs', '/session:uid=10001,gid=10001,mode=0700', '--tmpfs', '/spool:uid=10001,gid=10001,mode=0700', '-e', `UPLOADER_TOKEN=${token}`, 'cv-test-uploader']);
      const log = await until('it says something', async () => (await docker(['logs', near])).trim());
      assert.match(log, /^not started: .*Docker 28 or later/);
      assert.equal(await opens(near, '127.0.0.1', 47655), 'closed', 'it takes nothing');
      const first = (await docker(['network', 'inspect', net, '-f', '{{(index .IPAM.Config 0).Gateway}}'])).trim();
      assert.equal(await opens(near, first, port), 'open', 'without the setting it does lead there');
    } finally {
      await docker(['rm', '-f', near, host], { fails: true });
      await docker(['network', 'rm', net], { fails: true });
    }
  });

  await step('the uploader gets out only through the proxy, and only to Proton', async () => {
    const [{ NetworkSettings: { Networks: nets } }, { NetworkSettings: { Networks: dvrNets } }] = JSON.parse(await docker(['inspect', 'cv-test-proxy', 'cv-test-dvr-1']));
    const dvr = Object.values(dvrNets)[0].IPAddress;
    /** What comes back from an address, or `unreachable`. */
    const reach = (where, host, port, say) => docker([...where, 'bash', '-c',
      `timeout 4 bash -c 'exec 3<>/dev/tcp/${host}/${port}; printf "${say}" >&3; head -1 <&3' 2>/dev/null || echo unreachable`]).then(t => t.trim());
    /** Whether a connection opens at all, for what does not speak first. */
    const opens = (where, host, port) => docker([...where, 'bash', '-c', `timeout 4 bash -c 'exec 3<>/dev/tcp/${host}/${port}' 2>/dev/null && echo open || echo closed`]).then(t => t.trim());
    const uploader = ['exec', 'cv-test-uploader'], viewer = ['exec', 'cv-test-viewer'], ordinary = ['exec', 'cv-test-dvr-1'];
    const ask = target => reach(uploader, 'proxy', 3128, `CONNECT ${target} HTTP/1.1\\r\\n\\r\\n`);

    // A program that listens on this computer: on Docker Desktop only on its loopback
    // address, elsewhere on the address that containers know it by.
    const desktop = process.platform !== 'linux';
    const pc = desktop ? 'host.docker.internal' : (await docker(['network', 'inspect', 'cv-test_default', '-f', '{{(index .IPAM.Config 0).Gateway}}'])).trim();
    const listener = createServer(socket => { socket.on('error', () => {}); socket.end('secret of the PC\n'); });
    await new Promise(resolve => listener.listen(0, desktop ? '127.0.0.1' : pc, resolve));
    const { port } = listener.address();
    try {
      assert.equal(await reach(ordinary, pc, port, ''), 'secret of the PC', 'an ordinary network does lead there, so this tests something');
      assert.equal(await opens(uploader, pc, port), 'closed');
      const gateways = [...Object.values(nets).map(n => n.Gateway).filter(Boolean), '192.168.65.254'];
      for (const host of gateways) assert.equal(await opens(uploader, host, port), 'closed', host);
      for (const host of [pc, '127.0.0.1', ...gateways]) assert.match(await ask(`${host}:${port}`), /^HTTP\/1\.1 403 /);
      assert.match(await ask(`${pc}:443`), /^HTTP\/1\.1 403 /);
    } finally { listener.close(); }

    // Another private network, and the internet.
    assert.deepEqual([await opens(ordinary, dvr, 9000), await opens(ordinary, 'example.com', 443)], ['open', 'open'], 'an ordinary network leads there too');
    assert.equal(await opens(uploader, dvr, 9000), 'closed');
    assert.match(await ask(`${dvr}:9000`), /403/);
    for (const host of ['example.com', '1.1.1.1', 'drive-api.proton.me']) assert.equal(await opens(uploader, host, 443), 'closed', host);
    assert.match(await ask('example.com:443'), /^HTTP\/1\.1 403 /);
    assert.match(await ask('drive-api.proton.me:443'), /^HTTP\/1\.1 200 /);
    const logs = await docker(['logs', 'cv-test-proxy']);
    assert.match(logs, /^proxy: refused example\.com:443$/m);
    assert.match(logs, /^proxy: used drive-api\.proton\.me:443$/m);

    // Nobody else can use it.
    for (const host of ['proxy', ...Object.values(nets).map(n => n.IPAddress)]) assert.equal(await opens(viewer, host, 3128), 'closed', `the viewer reaches ${host}`);
    assert.equal(await opens(uploader, 'proxy', 3128), 'open');
    const [{ HostConfig: { PortBindings }, NetworkSettings: { Ports } }] = JSON.parse(await docker(['inspect', 'cv-test-proxy']));
    assert.deepEqual([PortBindings, Object.values(Ports).filter(Boolean)], [{}, []], 'no port is published');
  });
}

let failed = false;
try {
  await main();
} catch (e) {
  failed = true;
  console.log(e);
  console.log((await compose('logs', '--tail', '40').catch(() => '')).replaceAll(token, '[token]'));
}
await clear();
await docker(['rmi', 'cv-test-uploader-fake', 'cv-test-uploader', 'cv-test-viewer', 'cv-test-proxy', 'cv-test-dvr'], { fails: true });
rmSync(temp, { recursive: true });
console.log(failed ? 'FAILED' : 'all passed');
process.exitCode = failed ? 1 : 0;
