// The rules of playing a recording, apart from the browser's video machinery.

/** Seconds of video to have ready beyond what is on the screen. */
export const AHEAD = 25;

/** How far the server may send, or null if there is nothing new to tell it. */
export function credit(currentTime, paused, granted) {
  const until = Math.round((currentTime + AHEAD) * 10) / 10;
  return paused || until <= granted ? null : until;
}

/**
 * Which DVR time each moment of the video belongs to. A recording can have breaks,
 * after which the DVR's clock is further on than the video.
 */
export class Times {
  constructor(start) { this.marks = [{ media: 0, time: start }]; }

  mark(media, time) { this.marks.push({ media, time }); }

  toDvr(media) {
    const mark = this.marks.findLast(m => m.media <= media + 0.001) ?? this.marks[0];
    return mark.time + media - mark.media;
  }

  toMedia(time) {
    const at = this.marks.findLastIndex(m => m.time <= time);
    if (at < 0) return time - this.marks[0].time;
    const media = this.marks[at].media + time - this.marks[at].time;
    // A time inside a break is shown by the first picture after it.
    return Math.min(media, this.marks[at + 1]?.media ?? Infinity);
  }
}

/** Whether `t` is inside one of the ranges, given as [start, end] pairs. */
export const isBuffered = (ranges, t) => ranges.some(([from, to]) => t >= from - 0.05 && t < to - 0.1);

/**
 * Opens the video at a new place, at most once per `wait` ms, and only at the last
 * place asked for. `open` gets a function that says whether it is still wanted.
 */
export class LatestSeek {
  constructor(open, wait = 150, timers = globalThis) {
    Object.assign(this, { open, wait, timers, turn: 0, timer: null });
  }

  to(place) {
    const turn = this.cancel();
    this.timer = this.timers.setTimeout(() => this.open(place, () => turn === this.turn), this.wait);
  }

  now(place) {
    const turn = this.cancel();
    this.open(place, () => turn === this.turn);
  }

  /** Makes everything asked for so far out of date. */
  cancel() {
    this.timers.clearTimeout(this.timer);
    return ++this.turn;
  }
}

/** What to say about each error code, and whether trying again could help now. */
export const ERRORS = {
  login_refused: ['The recorder refused the login', 'To keep the account from being locked, it is not tried again for 15 minutes. Check the recorder’s username and password.'],
  unreachable: ['The recorder can’t be reached', 'Check that it is switched on and connected to the network.'],
  lost: ['The recorder stopped responding', 'This is often brief.'],
  failed: ['This recording couldn’t be played', 'The recorder answered with an error.'],
  busy: ['Too many recordings are playing', 'Close one on another device, then try again.'],
  empty: ['No video here', 'The recorder has nothing stored for this time.'],
  paused: ['Paused for a long time', 'The connection was closed to make room for others.'],
  bad_request: ['Something went wrong', 'Reloading the page may help.'],
  connection: ['Connection lost', 'The viewer can’t be reached.'],
  offline: ['You’re offline', 'It carries on when you’re connected again.'],
  unsupported: ['This browser can’t play the video', 'Try an up-to-date Chrome or Safari.'],
};

export const explain = code => {
  const [title, detail] = ERRORS[code] ?? ERRORS.failed;
  return { title, detail };
};
