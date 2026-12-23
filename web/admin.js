// Admin: for now, the devices that are signed in.

import { $, el, explainInto, getJson, icon, signedOut, toast } from './dom.js';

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

export function createAdmin() {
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
    enter() { document.title = 'Admin · Home Cameras'; $('remove-others').hidden = true; load(); },
    leave() { loading?.abort(); },
    wake: load,
    online: load,
  };
}
