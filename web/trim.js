// The part of the player that saves a recording, whole or trimmed.

import { $, setIcon, setText } from './dom.js';
import { LONGEST, isFinished, jobsFor, summary, trimTo } from './saving.js';
import { length, shownClock } from './time.js';

/** `preview` shows the picture at a time. `onTrim` is told when trimming begins or ends. */
export function createSaver(saves, { preview, onTrim }) {
  const button = $('save'), state = $('save-state');
  const handles = { from: $('trim-from'), to: $('trim-to') };
  let rec = null, part = null, place = 0;

  const whole = () => jobsFor(rec, saves.jobs).whole;

  function show() {
    if (!rec) return;
    const job = whole(), said = summary(rec, saves.jobs);
    // A save that failed or was cancelled can be asked for again.
    const busy = !!job && !(isFinished(job) && job.state !== 'saved');
    button.setAttribute('aria-disabled', busy);
    setText(button.querySelector('span'), job?.state === 'saved' ? 'Saved' : busy ? 'Saving' : 'Save');
    setIcon(button, job?.state === 'saved' ? 'saved' : 'save');
    setText(state, said ? [said.label === 'Saved' ? '' : `${said.label}.`, said.detail].filter(Boolean).join(' ') : '');
    state.dataset.look = said?.look ?? '';
  }

  function showPart() {
    const total = rec.end - rec.start;
    for (const [which, input] of Object.entries(handles)) {
      input.max = total;
      input.value = part[which];
      input.setAttribute('aria-valuetext', shownClock(rec.start + part[which]));
    }
    const track = $('trim-track');
    track.style.setProperty('--from', part.from / total);
    track.style.setProperty('--to', part.to / total);
    setText($('trim-start'), shownClock(rec.start + part.from));
    setText($('trim-end'), shownClock(rec.start + part.to));
    const long = part.to - part.from;
    setText($('trim-length'), long === LONGEST && total > LONGEST ? '15 min, the longest' : length(long));
  }

  function trim(on) {
    const wasOpen = !!part;
    part = null;
    if (on) {
      const total = rec.end - rec.start;
      // Too long to save whole: offer what is being watched.
      const from = total > LONGEST ? Math.min(Math.floor(place - rec.start), total - LONGEST) : 0;
      part = trimTo({ from, to: total }, 'from', from, total);
      showPart();
    }
    $('trimmer').hidden = !on;
    $('foot').hidden = on;
    $('scrubber').hidden = on;
    onTrim(on);
    if (on) handles.from.focus({ preventScroll: true });
    else if (wasOpen) $('trim').focus({ preventScroll: true });
  }

  button.addEventListener('click', () => {
    if (button.getAttribute('aria-disabled') === 'true') return;
    if (rec.end - rec.start > LONGEST) trim(true);
    else saves.save(rec.cam, rec.start, rec.end);
  });
  $('trim').addEventListener('click', () => trim(true));
  $('trim-cancel').addEventListener('click', () => trim(false));
  $('trim-save').addEventListener('click', () => {
    saves.save(rec.cam, rec.start + part.from, rec.start + part.to);
    trim(false);
  });
  for (const [which, input] of Object.entries(handles)) {
    input.addEventListener('input', () => {
      part = trimTo(part, which, Number(input.value), rec.end - rec.start);
      showPart();
      preview(rec.start + part[which]);
    });
  }
  saves.onChange(show);

  return {
    load(recording) { if (part) trim(false); rec = recording; place = rec.start; show(); },
    close() { if (part) trim(false); rec = null; },
    set place(at) { place = at; },
    get trimming() { return !!part; },
    stop: () => trim(false),
  };
}
