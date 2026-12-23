// The list of saves, kept up to date while a view that shows it is open.

import { Failure, getJson, signedOut, toast } from './dom.js';
import { isMoving, refusal } from './saving.js';
import { format, parse } from './time.js';

const SOON = 2000;
const LATER = 10_000;

export function createSaves() {
  const listeners = new Set();
  let jobs = [], proton = null, problem = null;
  let open = false, timer, loading;

  const read = job => ({ ...job, from: parse(job.start), to: parse(job.end) });
  const tell = () => { for (const listener of listeners) listener(); };

  async function load() {
    clearTimeout(timer);
    loading?.abort();
    const { signal } = loading = new AbortController();
    try {
      const reply = await getJson('/api/saves', signal);
      jobs = reply.saves.map(read);
      proton = reply.proton;
      problem = null;
    } catch (e) {
      if (e.name === 'AbortError') return;
      problem = e.code;
    }
    if (!open) return;
    timer = setTimeout(load, jobs.some(isMoving) || proton === 'checking' ? SOON : LATER);
    tell();
  }

  async function post(path, body) {
    let reply;
    try {
      reply = await fetch(path, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body ?? {}) });
    } catch { throw new Failure(navigator.onLine ? 'connection' : 'offline'); }
    if (reply.status === 401) { signedOut(); return new Promise(() => {}); }
    const answer = await reply.json().catch(() => ({}));
    if (!reply.ok) throw new Failure(answer.error ?? 'failed');
    const job = read(answer), at = jobs.findIndex(j => j.id === job.id);
    if (at < 0) jobs.push(job); else jobs[at] = job;
    tell();
    load();
    return job;
  }

  return {
    get jobs() { return jobs; },
    get proton() { return proton; },
    get problem() { return problem; },
    onChange(listener) { listeners.add(listener); },
    start() { open = true; load(); },
    stop() { open = false; clearTimeout(timer); loading?.abort(); },
    load,
    /** Saves a camera from one time to another, and says so. */
    async save(camera, start, end) {
      toast('Saving to Proton Drive');
      try {
        const job = await post('/api/saves', { camera, start: format(start), end: format(end) });
        if (job.error === 'signed_out') toast('Proton Drive is signed out. Admin says how to connect it.');
        else if (job.state === 'saved') toast('Already saved');
        return job;
      } catch (e) {
        toast(refusal(e.code));
        return null;
      }
    },
    async act(id, what) {
      try { await post(`/api/saves/${id}/${what}`); return true; } catch (e) {
        toast(refusal(e.code));
        return false;
      }
    },
  };
}
