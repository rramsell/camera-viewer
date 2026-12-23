// A small dialog that asks for one line of text, and the password for changes that need it.

import { $, Failure, postJson, setText } from './dom.js';

const dialog = $('ask'), input = $('ask-input'), problem = $('ask-problem'), done = $('ask-done');
let finish = null, attempt = null;

/**
 * Asks, and calls `submit` with the answer, which returns what is wrong with it, if
 * anything. Resolves to whether it was accepted.
 */
export function ask({ title, text, label, action, value = '', password = false, submit }) {
  setText($('ask-title'), title);
  setText($('ask-text'), text);
  setText($('ask-label'), label);
  setText(done, action);
  setText(problem, '');
  input.type = password ? 'password' : 'text';
  input.autocomplete = password ? 'current-password' : 'off';
  input.maxLength = password ? 1000 : 40;
  input.value = value;
  attempt = submit;
  dialog.showModal();
  input.select();
  return new Promise(resolve => { finish = resolve; });
}

function close(accepted) {
  dialog.close();
  input.value = '';
  finish?.(accepted);
  finish = attempt = null;
}

$('ask-form').addEventListener('submit', async e => {
  e.preventDefault();
  if (done.disabled) return;
  done.disabled = true;
  setText(problem, '');
  const wrong = await attempt(input.value);
  done.disabled = false;
  if (!finish) return;
  if (!wrong) { close(true); return; }
  setText(problem, wrong);
  input.select();
});
$('ask-cancel').addEventListener('click', () => close(false));
dialog.addEventListener('cancel', e => { e.preventDefault(); close(false); });
dialog.addEventListener('click', e => { if (e.target === dialog) close(false); });

const PROBLEMS = {
  wrong_password: 'That password isn’t right.',
  wait: 'Too many wrong passwords. Wait a minute, then try again.',
};
export const FAILED = 'That didn’t work. Try again.';
/** For a change that was made but could not be written to the disk. */
export const NOT_SAVED = 'Done, but it couldn’t be written down: it may be undone when the viewer restarts';

async function prove(password) {
  try { await postJson('/api/password', { password }); return ''; } catch (e) { return PROBLEMS[e.code] ?? FAILED; }
}

/**
 * Makes a change, asking for the web password first if it has been a while. Returns the
 * answer, or null if the password was not given. Fails like `postJson`.
 */
export async function withPassword(change) {
  try { return await change(); } catch (e) {
    if (!(e instanceof Failure) || e.code !== 'password_needed') throw e;
  }
  const given = await ask({
    title: 'Enter the password', text: 'This change needs the web password again.', label: 'Password', action: 'Continue', password: true, submit: prove,
  });
  return given ? change() : null;
}
