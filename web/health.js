// How things are going, in words. No page here, so that it can be tested on its own.

import { ERRORS } from './playback.js';

const many = (n, one, more = `${one}s`) => `${n} ${n === 1 ? one : more}`;

/** A length of time, roughly. */
export function roughly(seconds) {
  if (seconds < 90) return seconds < 60 ? 'less than a minute' : '1 minute';
  if (seconds < 3570) return many(Math.round(seconds / 60), 'minute');
  if (seconds < 86400) return many(Math.round(seconds / 3600), 'hour');
  return many(Math.round(seconds / 86400), 'day');
}
export const ago = seconds => (seconds < 10 ? 'just now' : `${roughly(seconds)} ago`);

/** How a camera is doing. `look` is good, busy, bad or none. */
export function cameraWords(camera) {
  const { state, watching, seen_ago: seen } = camera;
  if (state === 'live') return { look: 'good', label: 'Live now', detail: watching ? `${many(watching, 'viewer')}.` : '' };
  if (state === 'starting') return { look: 'none', label: 'Starting', detail: '' };
  if (state === 'trouble') return { look: 'bad', label: 'No picture', detail: seen === null ? 'Check its power and cable, then open Live.' : `The last one was ${ago(seen)}.` };
  if (state === 'ok') return { look: 'good', label: 'Working', detail: `Last seen ${ago(seen)}.` };
  return { look: 'none', label: 'Not used yet', detail: 'Open Live to see it.' };
}

/** The recorder, for live video and for recordings. The worse of the two comes first. */
export function recorderWords({ live, recordings }) {
  if (recordings.error === 'login_refused') {
    const again = recordings.retry_in ? ` The next try is in ${roughly(recordings.retry_in)} at the earliest.` : '';
    return { look: 'bad', label: ERRORS.login_refused[0], detail: `Check its username and password with “just setup”.${again}` };
  }
  if (live.state === 'trouble') return { look: 'bad', label: 'No live video', detail: 'Check that the recorder is switched on and connected to the network.' };
  if (recordings.state === 'trouble') return { look: 'bad', label: 'Recordings can’t be read', detail: `${ERRORS[recordings.error]?.[0] ?? 'It answered with an error'}. It is asked again when somebody opens Recordings.` };
  if (live.state === 'unknown' && recordings.state === 'unknown') return { look: 'none', label: 'Not used yet', detail: '' };
  const last = Math.min(...[live.ok_ago, recordings.state === 'connected' ? 0 : recordings.ok_ago].filter(t => t !== null));
  return { look: 'good', label: 'Working', detail: Number.isFinite(last) ? `Last heard from ${ago(last)}.` : '' };
}

/** The save queue in one sentence or two, or nothing if there is nothing to say. */
export function savesWords({ waiting, oldest_ago: oldest, last_saved_ago: last }) {
  return [
    waiting ? `${many(waiting, 'save')} waiting, ${waiting > 1 ? 'the oldest ' : ''}for ${roughly(oldest)}.` : '',
    last === null ? '' : `Last saved ${ago(last)}.`,
  ].filter(Boolean).join(' ');
}

/** Everything that needs somebody to look at it, as short sentences. */
export function problems({ recorder, cameras, saves }) {
  const list = [], box = recorderWords(recorder);
  if (box.look === 'bad') list.push(box.label);
  // If nothing works, it is the recorder, which has been said.
  if (recorder.live.state !== 'trouble') for (const c of cameras) if (c.state === 'trouble') list.push(`${c.name}: no picture`);
  if (saves.proton === 'signed_out') list.push('Proton Drive: signed out');
  if (saves.proton === 'unreachable') list.push('The uploader isn’t running');
  if (saves.needs_attention) list.push(`${many(saves.needs_attention, 'save')} not working for more than a day`);
  return list;
}

const seconds = t => (t === null ? 'never' : t < 60 ? `${t} s ago` : `${roughly(t)} ago`);
const row = (name, value) => (value === null || value === undefined || value === '' ? [] : [[name, String(value)]]);

/** Technical details: pairs of a name and a value. */
export function cameraDetails(camera) {
  return [
    ...row('Channel', camera.id),
    ...camera.streams.flatMap(s => row(`Stream, ${s.quality}`, [
      s.pictures_per_second === null ? 'measuring' : `${s.pictures_per_second} pictures/s, ${(s.kilobits_per_second / 1000).toFixed(1)} Mbit/s`,
      many(s.viewers, 'viewer'), `last video ${s.last_video_ago === null ? 'never' : `${s.last_video_ago} s ago`}`, `running for ${roughly(s.running)}`].join(', '))),
    ...(camera.streams.length ? [] : row('Stream', 'none running')),
    ...row('Last still picture', seconds(camera.picture_ago)),
    ...(camera.trouble ? row('Last problem', `${camera.trouble}, ${seconds(camera.trouble_ago)}`) : []),
  ];
}

export function recorderDetails({ live, recordings, port, playing, places }) {
  const states = { ok: 'worked when last used', connected: 'signed in', connecting: 'signing in', trouble: 'failing', unknown: 'not used yet' };
  const last = (what, t) => (t === null ? '' : `, last ${what} ${seconds(t)}`);
  return [
    ...row('Live video, port 554', states[live.state] + last('seen', live.ok_ago)),
    ...row(`Recordings, port ${port}`, states[recordings.state] + last('answer', recordings.ok_ago)),
    ...row('Last problem', recordings.detail),
    ...row('Next login', recordings.retry_in ? `in ${recordings.retry_in} s at the earliest` : ''),
    ...row('Recordings being read', `${playing} of ${places}`),
  ];
}

export const viewerDetails = ({ version, build, ffmpeg }) => [...row('Version', `${version} (${build})`), ...row('ffmpeg processes', ffmpeg)];
