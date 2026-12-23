// Admin: the saves, and the devices that are signed in.

import { $, el, explainInto, getJson, icon, signedOut, toast } from './dom.js';
import { connection, describe, isFinished } from './saving.js';
import { dateAt, shortDate, shownClock } from './time.js';

/** Finished saves shown before asking for more. */
const RECENT = 5;

/** When a device was last used. Unlike the DVR's times these are real instants. */
function lastUsed(seconds) {
  const ago = Date.now() / 1000 - seconds;
  if (ago < 120) return 'Active now';
  const words = new Intl.RelativeTimeFormat('en', { numeric: 'auto' });
  if (ago < 3600) return `Active ${words.format(-Math.round(ago / 60), 'minute')}`;
  if (ago < 86400) return `Active ${words.format(-Math.round(ago / 3600), 'hour')}`;
  return `Active ${words.format(-Math.round(ago / 86400), 'day')}`;
}

const day = seconds => new Intl.DateTimeFormat('en-US', { day: 'numeric', month: 'short', year: 'numeric' }).format(seconds * 1000);

const LOOKS = { waiting: 'save', sending: 'save', saved: 'saved', trouble: 'alert', cancelled: 'close' };

function createSavesList({ cameras }, saves) {
  const names = new Map(cameras.map(c => [c.id, c.name]));
  let all = false, shown = '', active = false;

  function row(job) {
    const { look, label, detail } = describe(job), name = names.get(job.camera) ?? `Camera ${job.camera}`;
    const when = `${shortDate(dateAt(job.from))}, ${shownClock(job.from)} to ${shownClock(job.to)}`;
    const button = (what, text) => el('button', { className: 'button', textContent: text, data: { what }, aria: { label: `${text} ${name}, ${when}` },
      on: { click: async e => { e.target.disabled = true; if (!await saves.act(job.id, what)) e.target.disabled = false; } } });
    const again = !job.state.match(/^(fetching|uploading|saved)$/) && (job.state !== 'queued' || job.error);
    return el('li', { className: 'job', data: { look, id: job.id } }, icon(LOOKS[look]),
      el('div', {}, el('b', { textContent: name }), el('p', { className: 'quiet', textContent: when }),
        el('p', { className: 'state' }, el('span', { textContent: detail ? `${label}.` : label }), detail ? ` ${detail}` : null)),
      el('div', { className: 'jobactions' }, again ? button('retry', 'Retry') : null, isFinished(job) ? null : button('cancel', 'Cancel')));
  }

  function show() {
    if (!active) return;
    const { proton, problem } = saves;
    const state = JSON.stringify([all, proton, problem, saves.jobs]);
    if (state === shown) return;
    shown = state;
    const focused = document.activeElement?.closest?.('.job'), what = document.activeElement?.dataset?.what;
    if (problem && !proton) { $('proton').replaceChildren(explainInto(problem, saves.load, 'The saves couldn’t be loaded')); return; }
    const { ok, label, detail, steps } = connection(proton);
    $('proton').replaceChildren(el('div', { className: 'proton', data: { state: proton ?? 'checking' } }, icon(ok ? 'saved' : 'alert'),
      el('div', {}, el('b', { textContent: `Proton Drive: ${label[0].toLowerCase()}${label.slice(1)}` }), detail ? el('p', { textContent: detail }) : null,
        ...(steps ?? []).map(s => el('code', { textContent: s })))));

    const open = saves.jobs.filter(j => !isFinished(j)), done = saves.jobs.filter(isFinished).sort((a, b) => b.updated - a.updated);
    const list = [...open, ...(all ? done : done.slice(0, RECENT))];
    $('saves').replaceChildren(...!list.length
      ? [proton === 'not_set_up' ? '' : el('p', { className: 'empty', textContent: 'Nothing here yet. Open a recording and press Save.' })]
      : [el('ul', { className: 'rows' }, ...list.map(row)),
        done.length > RECENT && !all ? el('button', { className: 'button', textContent: `Show all ${done.length} finished`, on: { click: () => { all = true; show(); } } }) : '']);
    if (focused) {
      const now = [...$('saves').querySelectorAll('.job')].find(j => j.dataset.id === focused.dataset.id);
      (now?.querySelector(`[data-what="${what}"]`) ?? now?.querySelector('button') ?? $('saves').querySelector('button'))?.focus({ preventScroll: true });
    }
  }
  saves.onChange(show);
  return {
    enter() { active = true; all = false; shown = ''; show(); },
    leave() { active = false; $('saves').replaceChildren(); },
  };
}

export function createAdmin(config, saves) {
  const savesList = createSavesList(config, saves);
  const box = $('devices');
  let loading = null;

  function row(device) {
    const kind = /iPhone|Android|phone/i.test(device.label) ? 'phone' : 'computer';
    const details = [device.me ? 'This device' : lastUsed(device.last), `signed in ${day(device.created)}`,
      device.trusted ? null : 'not trusted'].filter(Boolean).join(' · ');
    return el('li', { className: 'device' }, icon(kind),
      el('div', {}, el('b', { textContent: device.label }), el('p', { className: 'quiet', textContent: details })),
      device.me ? null : el('button', { className: 'button', textContent: 'Remove', aria: { label: `Remove ${device.label}` },
        on: { click: e => remove(e.target, { id: device.id }, 'Device signed out') } }));
  }

  async function load() {
    loading?.abort();
    const { signal } = loading = new AbortController();
    if (!box.querySelector('li')) box.replaceChildren(el('div', { className: 'skeleton' }), el('div', { className: 'skeleton' }));
    try {
      const list = await getJson('/api/devices', signal);
      box.replaceChildren(el('ul', { className: 'rows' }, ...list.map(row)));
      $('remove-others').hidden = list.length < 2;
    } catch (e) {
      if (e.name !== 'AbortError') box.replaceChildren(explainInto(e.code, load));
    }
  }

  async function remove(button, form, done) {
    button.disabled = true;
    try {
      const reply = await fetch('/devices', { method: 'POST', body: new URLSearchParams(form) });
      if (new URL(reply.url).pathname === '/login') { signedOut(); return; }
      if (!reply.ok) throw new Error();
      toast(done);
      await load();
      $('admin').querySelector('.device .button, .actions .button:not([hidden])')?.focus();
    } catch {
      toast('That didn’t work. Try again.');
      button.disabled = false;
    }
  }

  $('remove-others').addEventListener('click', async e => {
    await remove(e.target, { others: '1' }, 'All other devices signed out');
    e.target.disabled = false;
  });

  return {
    enter() { document.title = 'Admin · Home Cameras'; $('remove-others').hidden = true; savesList.enter(); saves.start(); load(); },
    leave() { loading?.abort(); saves.stop(); savesList.leave(); },
    sleep() { saves.stop(); },
    wake() { saves.start(); load(); },
    online() { saves.start(); load(); },
  };
}
