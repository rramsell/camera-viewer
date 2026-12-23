// Small helpers for building the page. Text always goes in as text, never as markup.

import { explain } from './playback.js';

export const $ = id => document.getElementById(id);

/** Creates an element. `props` are properties, except for `data`, `aria` and `on`. */
export function el(tag, { data = {}, aria = {}, on = {}, ...props } = {}, ...children) {
  const node = Object.assign(document.createElement(tag), props);
  Object.assign(node.dataset, data);
  for (const [k, v] of Object.entries(aria)) if (v !== undefined) node.setAttribute(`aria-${k}`, v);
  for (const [k, v] of Object.entries(on)) node.addEventListener(k, v);
  node.append(...children.filter(c => c !== null && c !== undefined));
  return node;
}

export function icon(name) {
  const ns = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(ns, 'svg'), use = document.createElementNS(ns, 'use');
  use.setAttribute('href', `#i-${name}`);
  svg.setAttribute('aria-hidden', 'true');
  svg.append(use);
  return svg;
}

export const setIcon = (button, name) => button.querySelector('use').setAttribute('href', `#i-${name}`);

/** Changes text only if it differs, so that screen readers are not told it again. */
export function setText(node, text) {
  if (node.textContent !== text) node.textContent = text;
}

let toastTimer;
export function toast(text) {
  const node = $('toast');
  node.textContent = text;
  node.classList.add('show');
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => node.classList.remove('show'), Math.max(2500, text.length * 80));
}

/** Leaves for the sign-in page, which says why. */
export function signedOut() { location.replace('/login?ended'); }

export class Failure extends Error {
  constructor(code) { super(code); this.code = code; }
}

/** GETs JSON from this site. Fails with a code that `explain` knows. */
export async function getJson(path, signal) {
  let reply;
  try { reply = await fetch(path, { signal, cache: 'no-store' }); } catch (e) {
    if (e.name === 'AbortError') throw e;
    throw new Failure(navigator.onLine ? 'connection' : 'offline');
  }
  if (reply.status === 401) { signedOut(); return new Promise(() => {}); }
  if (!reply.ok) throw new Failure('failed');
  return reply.json();
}

/** POSTs JSON to this site. Fails with the code in the answer. */
export async function postJson(path, body = {}) {
  let reply;
  try {
    reply = await fetch(path, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) });
  } catch { throw new Failure(navigator.onLine ? 'connection' : 'offline'); }
  if (reply.status === 401) { signedOut(); return new Promise(() => {}); }
  const answer = await reply.json().catch(() => ({}));
  if (!reply.ok) throw new Failure(answer.error ?? 'failed');
  return answer;
}

/** Lets the server's log show what went wrong in the page. */
export function report(message) {
  try { navigator.sendBeacon('/log', message); } catch { /* only a log line */ }
}

const Source = window.ManagedMediaSource || window.MediaSource;

export const canPlay = codec => !!Source?.isTypeSupported(`video/mp4; codecs="${codec}"`);

/** A new, silent video element fed by a media source, which `ready` gets once open. */
export function openVideo(ready) {
  const video = el('video', { muted: true, playsInline: true, disableRemotePlayback: true });
  const source = new Source(), url = URL.createObjectURL(source);
  source.addEventListener('sourceopen', () => { URL.revokeObjectURL(url); ready(source); }, { once: true });
  video.src = url;
  return { video, source };
}

export function dropVideo(video) {
  video.removeAttribute('src');
  video.load();
  video.remove();
}

export const socketUrl = path => `wss://${location.host}${path}`;

/**
 * Full screen, with an entry in the history so that Back leaves it. Android's Back
 * does so by itself without using the entry up, so it is taken back afterwards.
 */
export async function toggleFull(node, video) {
  if (document.fullscreenElement) { await document.exitFullscreen(); return; }
  if (!node.requestFullscreen) { video?.webkitEnterFullscreen?.(); return; }
  try { await node.requestFullscreen({ navigationUI: 'hide' }); } catch { return; }
  history.pushState({ ...history.state, full: true }, '');
  // For phones held upright. Computers refuse, which is fine.
  screen.orientation?.lock?.('landscape').catch(() => {});
}

document.addEventListener('fullscreenchange', () => {
  document.documentElement.classList.toggle('full', !!document.fullscreenElement);
  if (!document.fullscreenElement && history.state?.full) history.back();
});

/** A refused socket looks the same as a lost one, so ask whether this is signed in. */
export function checkSignedIn() { getJson('/api/devices').catch(() => {}); }

/** The usual box for a problem, with a way to try again if there is one. */
export function explainInto(code, again, what) {
  const { title: usual, detail } = explain(code);
  const title = what ?? usual;
  return el('div', { className: 'problem', data: { code } }, icon('alert'),
    el('div', {}, el('b', { textContent: title }), el('p', { textContent: detail })),
    again ? el('button', { className: 'button', textContent: 'Retry', on: { click: again } }) : null);
}
