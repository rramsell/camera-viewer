// The DVR's times are plain local times with no zone. Here they are whole seconds
// since 2000-01-01 00:00:00 on the DVR's own clock, worked out without `Date`, so
// that neither UTC nor the browser's time zone can ever shift them.

const DAY = 86400;
const MONTHS = ['January', 'February', 'March', 'April', 'May', 'June', 'July', 'August',
  'September', 'October', 'November', 'December'];
export const WEEKDAYS = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'];

const leap = y => (y % 4 === 0 && y % 100 !== 0) || y % 400 === 0;
export const daysInMonth = (y, m) => [31, leap(y) ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][m - 1];
const pad = n => String(n).padStart(2, '0');

/** Days from 2000-01-01 to a date written YYYY-MM-DD. */
export function dayNumber(date) {
  const [y, m, d] = date.split('-').map(Number);
  const past = y - 2000;
  let days = past * 365 + Math.ceil(past / 4) - Math.ceil(past / 100) + Math.ceil(past / 400);
  for (let i = 1; i < m; i++) days += daysInMonth(y, i);
  return days + d - 1;
}

export function dateOf(dayNumber) {
  let y = 2000, m = 1, left = dayNumber;
  while (left >= (leap(y) ? 366 : 365)) left -= leap(y++) ? 366 : 365;
  while (left >= daysInMonth(y, m)) left -= daysInMonth(y, m++);
  return `${y}-${pad(m)}-${pad(left + 1)}`;
}

/** Reads YYYY-MM-DDTHH:MM:SS. */
export function parse(text) {
  const [date, time] = text.split('T');
  const [h, m, s] = time.split(':').map(Number);
  return dayNumber(date) * DAY + h * 3600 + m * 60 + s;
}

export const dateAt = t => dateOf(Math.floor(t / DAY));
export const startOfDay = date => dayNumber(date) * DAY;

/** HH:MM:SS, as in the API and in addresses. People are shown `shownClock`. */
export function clock(t) {
  const s = Math.floor(t) % DAY;
  return `${pad(Math.floor(s / 3600))}:${pad(Math.floor(s / 60) % 60)}:${pad(s % 60)}`;
}

export const format = t => `${dateAt(t)}T${clock(t)}`;

/** "3:04:25 PM" */
export function shownClock(t) {
  const [h, m, s] = clock(t).split(':');
  return `${h % 12 || 12}:${m}:${s} ${h < 12 ? 'AM' : 'PM'}`;
}

/** "6 AM" or "6:15 AM", for a time of day in seconds. Midnight at either end is 12 AM. */
export const hourLabel = t => shownClock(t).replace(/:\d\d /, ' ').replace(':00 ', ' ');

/** 0 is Sunday. 2000-01-01 was a Saturday. */
export const weekday = date => (dayNumber(date) + 6) % 7;

/** "Thursday, December 10" */
export function longDate(date) {
  const [, m, d] = date.split('-').map(Number);
  return `${WEEKDAYS[weekday(date)]}, ${MONTHS[m - 1]} ${d}`;
}

/** "Dec 10, 2026" */
export function shortDate(date) {
  const [y, m, d] = date.split('-').map(Number);
  return `${MONTHS[m - 1].slice(0, 3)} ${d}, ${y}`;
}

export const monthTitle = month => `${MONTHS[Number(month.slice(5, 7)) - 1]} ${month.slice(0, 4)}`;

export function addMonths(month, n) {
  const [y, m] = month.split('-').map(Number);
  const at = y * 12 + m - 1 + n;
  return `${Math.floor(at / 12)}-${pad(at % 12 + 1)}`;
}

/** "35 s", "2 min 5 s" or "1 h 4 min" */
export function length(seconds) {
  const s = Math.max(0, Math.round(seconds));
  if (s < 60) return `${s} s`;
  if (s < 3600) return `${Math.floor(s / 60)} min${s % 60 ? ` ${s % 60} s` : ''}`;
  return `${Math.floor(s / 3600)} h${Math.floor(s / 60) % 60 ? ` ${Math.floor(s / 60) % 60} min` : ''}`;
}

/** "0:35", "12:05" or "1:04:00" */
export function position(seconds) {
  const s = Math.max(0, Math.floor(seconds)), h = Math.floor(s / 3600);
  const m = Math.floor(s / 60) % 60;
  return `${h ? `${h}:${pad(m)}` : m}:${pad(s % 60)}`;
}

/** Today where the person is. The only question put to the browser's own clock. */
export function today(now = new Date()) {
  return `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())}`;
}
