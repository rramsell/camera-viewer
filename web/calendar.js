// What each day of the calendar shows. A grey day is a promise that the DVR said it
// is empty, so anything less certain has a state of its own.

import { dateOf, dayNumber, daysInMonth, weekday } from './time.js';

/** The weeks of a month (YYYY-MM), with null for days outside it. */
export function weeks(month, firstWeekday = 1) {
  const first = `${month}-01`;
  const [y, m] = month.split('-').map(Number);
  const cells = Array((weekday(first) - firstWeekday + 7) % 7).fill(null);
  for (let d = 0; d < daysInMonth(y, m); d++) cells.push(dateOf(dayNumber(first) + d));
  while (cells.length % 7) cells.push(null);
  return Array.from({ length: cells.length / 7 }, (_, i) => cells.slice(i * 7, i * 7 + 7));
}

/**
 * Adds a reply from the server to what is known: a map from date to the state of
 * each camera. While an answer is being refreshed the last one stands. If that
 * fails, recordings seen before are still there, but "none" is no longer certain.
 */
export function merge(known, reply) {
  const out = { ...known };
  for (const { date, cameras } of reply.days) {
    const before = known[date] ?? {}, now = {};
    for (const [cam, state] of Object.entries(cameras)) {
      const keep = state === 'unknown' && (before[cam] === 'yes' || (before[cam] === 'no' && reply.pending));
      now[cam] = keep ? before[cam] : state;
    }
    out[date] = now;
  }
  return out;
}

/** One state for the cameras being shown: yes, no or unknown. */
export function combine(states, cams) {
  const all = cams.map(c => states?.[c] ?? 'unknown');
  return all.includes('yes') ? 'yes' : all.includes('unknown') ? 'unknown' : 'no';
}

/** What a day looks like, and whether it can be chosen. */
export function dayView(date, { known, cams, today, pending }) {
  const state = combine(known[date], cams);
  if (state === 'yes') return { look: 'yes', selectable: true };
  // The DVR may be in a zone where tomorrow has begun, but then it says "yes".
  if (date > today) return { look: 'future', selectable: false };
  if (state === 'no') return { look: 'no', selectable: false };
  return { look: pending ? 'loading' : 'failed', selectable: true };
}

/**
 * The day to open at first: the latest with recordings. Undefined while a later day
 * might still turn out to have some, and null if there are none at all.
 */
export function latestDay(dates, options) {
  for (const date of [...dates].reverse()) {
    const { look } = dayView(date, options);
    if (look === 'yes') return date;
    if (look === 'loading') return undefined;
  }
  return null;
}
