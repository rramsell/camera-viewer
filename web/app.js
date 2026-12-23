// Starts the page, and keeps the view on the screen in step with the address.
//
// The history is kept short so that Back does what it does in a native app: it leaves
// full screen, then the player, then goes to Live, then leaves. `depth` in the state
// is the number of entries above Live, or 0 if the page was opened at another view.

import { $, setText } from './dom.js';
import { createAdmin } from './admin.js';
import { createLive } from './live.js';
import { createRecordings } from './recordings.js';
import { createSaves } from './saves.js';

const config = JSON.parse($('config').textContent);
const depth = () => history.state?.depth ?? 0;

const router = {
  /** Adds an entry, such as for the player. */
  push(url, state) { history.pushState({ ...state, depth: depth() + 1 }, '', url); show(); },
  replace(url) { history.replaceState({ ...history.state }, '', url); show(); },
};

const saves = createSaves();
const views = {
  live: createLive(config),
  recordings: createRecordings(config, router, saves),
  admin: createAdmin(config, saves),
};
const viewAt = path => ({ '/recordings': 'recordings', '/admin': 'admin' })[path] ?? 'live';
let current = null;

function show() {
  const name = viewAt(location.pathname);
  if (name !== current) {
    views[current]?.leave();
    for (const key of Object.keys(views)) $(key).hidden = key !== name;
    for (const link of document.querySelectorAll('.nav a')) {
      if (link.dataset.view === name) link.setAttribute('aria-current', 'page');
      else link.removeAttribute('aria-current');
    }
    document.documentElement.dataset.view = name;
    current = name;
    scrollTo(0, 0);
    views[name].enter(new URLSearchParams(location.search));
  } else views[name].update?.(new URLSearchParams(location.search));
}

function go(name, url) {
  if (name === current) { scrollTo({ top: 0 }); return; }
  if (name === 'live' && depth()) { history.go(-depth()); return; }
  if (current === 'live') history.pushState({ depth: 1 }, '', url);
  else history.replaceState({ depth: depth() }, '', url);
  show();
}

document.querySelector('.nav').addEventListener('click', e => {
  const link = e.target.closest('a');
  if (!link || e.ctrlKey || e.metaKey || e.shiftKey || e.button) return;
  e.preventDefault();
  go(link.dataset.view, link.href);
});

addEventListener('popstate', () => {
  if (document.fullscreenElement && !history.state?.full) document.exitFullscreen();
  show();
});

document.addEventListener('visibilitychange', () => {
  if (document.hidden) views[current].sleep?.();
  else views[current].wake?.();
});

function online() {
  $('offline').hidden = navigator.onLine;
  if (navigator.onLine) views[current]?.online?.();
}
addEventListener('online', online);
addEventListener('offline', online);

document.addEventListener('keydown', e => {
  if (e.ctrlKey || e.metaKey || e.altKey) return;
  if (views[current].key?.(e)) e.preventDefault();
});

// Reloading always leaves full screen, so its entry is out of date.
if (history.state?.full) history.back();
setText($('live-message'), 'Connecting…');
online();
show();
