// What saves look like in words, and which one belongs to a recording. No page here, so
// that it can be tested on its own.

import { explain } from './playback.js';

/** The longest that can be saved at once, in seconds. */
export const LONGEST = 15 * 60;

const finished = state => state === 'saved' || state === 'failed' || state === 'cancelled';
export const isFinished = job => finished(job.state);
/** Whether something may happen to it any moment. */
export const isMoving = job => !finished(job.state) && job.retry_in === null;

/** Why a save has not worked yet, or why one was not accepted. */
const REASONS = {
  login_refused: 'The recorder refused the login.',
  dvr_unreachable: 'The recorder can’t be reached.',
  dvr_lost: 'The recorder stopped responding.',
  dvr_failed: 'The recorder answered with an error.',
  dvr_busy: 'The recorder is busy.',
  short: 'The recorder didn’t send all of the video.',
  too_much: 'The recorder sent far more video than there can be.',
  gone: 'The recorder no longer has this recording.',
  uploader: 'The uploader isn’t answering.',
  busy: 'The uploader is still busy.',
  processing: 'The video couldn’t be made into a file.',
  signed_out: 'Proton Drive is signed out.',
  full: 'Proton Drive is full.',
  rate_limited: 'Proton asked to wait.',
  network: 'Proton couldn’t be reached.',
  timeout: 'It took too long.',
  mismatch: 'Proton doesn’t list the whole file.',
  unknown: 'Something unexpected went wrong.',
};

const REFUSALS = {
  not_set_up: 'Saving isn’t set up yet. Admin says how.',
  not_listed: 'The recorder no longer lists this recording',
  queue_full: 'Too many recordings are waiting already',
  already_waiting: 'This is part of a longer save that is still waiting',
  not_saved: 'This couldn’t be written down, so it may be forgotten if the viewer restarts',
  bad_request: 'That can’t be saved',
  failed: 'That didn’t work. Try again.',
};
export const refusal = code => REFUSALS[code] ?? explain(code).title;

/** What a finished save leaves out, because the recorder doesn’t have it. */
function gaps({ missing }) {
  if (!missing) return '';
  const long = missing < 90 ? `${missing} s` : `${Math.round(missing / 60)} min`;
  return `The recorder has no video for about ${long} of it.`;
}

function inTime(seconds) {
  if (seconds < 60) return 'shortly';
  if (seconds < 3570) return `in ${Math.round(seconds / 60)} min`;
  return 'in an hour';
}

/**
 * A job in words: `label` for a list, and `detail` with the reason if there is one.
 * `look` is waiting, sending, saved, trouble or cancelled.
 */
export function describe(job) {
  const why = REASONS[job.error] ?? '';
  const again = job.retry_in === null ? 'shortly' : inTime(job.retry_in);
  const sent = job.files.length;
  const attention = job.needs_attention ? 'It has not worked for more than a day. ' : '';
  switch (job.state) {
    case 'queued':
      return { look: 'waiting', label: 'Waiting', detail: job.error === 'growing' ? 'Until the recording has ended.' : '' };
    case 'fetching':
    case 'uploading':
      return { look: 'sending', label: 'Sending', detail: sent ? `Part ${sent + 1}. A long recording is sent in parts.` : '' };
    case 'saved':
      return { look: 'saved', label: job.missing ? 'Saved, with gaps' : 'Saved', detail: [gaps(job), sent > 1 ? `In ${sent} parts.` : ''].filter(Boolean).join(' ') };
    case 'retrying':
      return { look: 'trouble', label: `Trying again ${again}`, detail: attention + why };
    case 'paused':
      return job.error === 'full'
        ? { look: 'trouble', label: `Trying again ${again}`, detail: `${attention}${why} Make room there, then press Retry.` }
        : { look: 'trouble', label: 'Waiting for Proton Drive', detail: attention + why };
    case 'failed':
      return { look: 'trouble', label: 'Couldn’t be saved', detail: why };
    default:
      return { look: 'cancelled', label: 'Cancelled', detail: job.error || sent ? 'Some of it may have reached Proton Drive.' : '' };
  }
}

/** Whether Proton is connected, and what to do if it is not. `steps` are commands. */
export function connection(proton) {
  const where = 'On the computer that runs the viewer, run';
  return {
    connected: { ok: true, label: 'Connected', detail: 'Recordings go to the folder security_camera_footage.' },
    signed_out: { label: 'Signed out', detail: `Saves are waiting. ${where} this and open the link it shows. They carry on by themselves.`, steps: ['just proton-login'] },
    trouble: { label: 'Proton can’t be reached', detail: 'This is often brief. Saves are tried again by themselves.' },
    unreachable: { label: 'The uploader isn’t running', detail: `${where}:`, steps: ['just up'] },
    not_set_up: { label: 'Not set up', detail: `${where} these, one after the other:`, steps: ['just setup', 'just up', 'just proton-login'] },
  }[proton] ?? { ok: true, label: 'Checking…', detail: '' };
}

/** The save of a whole recording, and the newest of any part of it. */
export function jobsFor(recording, jobs) {
  const { cam, start, end } = recording;
  const mine = jobs.filter(j => j.camera === cam && j.from < end && j.to > start && j.state !== 'cancelled');
  const whole = mine.findLast(j => j.from <= start && j.to >= end);
  return { whole, part: mine.findLast(j => j !== whole) };
}

/** What a recording's own line says about saving, or null. */
export function summary(recording, jobs) {
  const { whole, part } = jobsFor(recording, jobs);
  if (whole) return describe(whole);
  if (!part) return null;
  const said = describe(part);
  return { ...said, label: said.look === 'saved' ? said.label.replace('Saved', 'Part saved') : `Part: ${said.label[0].toLowerCase()}${said.label.slice(1)}` };
}

/**
 * Moves one end of the part to be saved, in seconds from the start of a recording
 * `total` long. The other end gives way to keep the part from 1 s to 15 min long.
 */
export function trimTo(part, which, value, total) {
  let { from, to } = part;
  if (which === 'from') {
    from = Math.max(0, Math.min(value, total - 1));
    to = Math.min(Math.max(to, from + 1), from + LONGEST);
  } else {
    to = Math.max(1, Math.min(value, total));
    from = Math.max(Math.min(from, to - 1), to - LONGEST);
  }
  return { from, to };
}
