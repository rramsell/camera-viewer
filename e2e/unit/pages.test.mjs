// The pages' own logic, without a browser. Run in several time zones by run.mjs.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import * as T from '../../web/time.js';
import { combine, dayView, latestDay, merge, weeks } from '../../web/calendar.js';
import { DAY, TARGET, clampScale, fit, labelStep, layout, maxScale, zoomInto } from '../../web/timeline.js';
import * as S from '../../web/saving.js';
import * as H from '../../web/health.js';
import { AHEAD, ERRORS, LatestSeek, Times, credit, explain, isBuffered } from '../../web/playback.js';

test('every day of 40 years counts up by one, with the right weekday', () => {
  let n = 0;
  for (let y = 2000; y < 2040; y++) for (let m = 1; m <= 12; m++) for (let d = 1; d <= T.daysInMonth(y, m); d++) {
    const date = `${y}-${String(m).padStart(2, '0')}-${String(d).padStart(2, '0')}`;
    assert.equal(T.dayNumber(date), n);
    assert.equal(T.dateOf(n), date);
    assert.equal(T.weekday(date), new Date(Date.UTC(y, m - 1, d)).getUTCDay(), date);
    n++;
  }
});

test('times come back as written, whatever the zone and clock changes', () => {
  // Each is skipped or repeated by a clock change somewhere.
  for (const t of ['2026-03-29T01:30:00', '2026-03-08T02:30:00', '2026-11-01T01:30:00', '2026-10-25T02:59:59',
    '2024-02-29T23:59:59', '2027-01-01T00:00:00', '2011-12-30T12:00:00']) assert.equal(T.format(T.parse(t)), t);
  assert.equal(T.parse('2026-03-08T03:00:00') - T.parse('2026-03-08T01:59:59'), 3601);
  assert.equal(T.clock(T.parse('2026-12-10T08:05:09') + 0.9), '08:05:09');
  assert.equal(T.startOfDay('2026-12-10'), T.parse('2026-12-10T00:00:00'));
});

test('dates and lengths in words', () => {
  assert.equal(T.longDate('2026-12-10'), 'Thursday, December 10');
  assert.equal(T.shortDate('2026-12-10'), 'Dec 10, 2026');
  assert.equal(T.monthTitle('2026-02'), 'February 2026');
  assert.equal(T.addMonths('2026-12', 1), '2027-01');
  assert.equal(T.addMonths('2026-01', -1), '2025-12');
  assert.deepEqual([0, 35.9, 725, 3840].map(T.position), ['0:00', '0:35', '12:05', '1:04:00']);
  assert.deepEqual([0, 35, 60, 125, 3600, 3900].map(T.length), ['0 s', '35 s', '1 min', '2 min 5 s', '1 h', '1 h 5 min']);
});

test('times of day as people in the US write them', () => {
  const shown = time => T.shownClock(T.parse(`2026-12-10T${time}`));
  assert.deepEqual(['00:00:00', '03:04:25', '11:59:59', '12:00:00', '15:04:25', '23:59:59'].map(shown),
    ['12:00:00 AM', '3:04:25 AM', '11:59:59 AM', '12:00:00 PM', '3:04:25 PM', '11:59:59 PM']);
  assert.equal(T.shownClock(T.parse('2026-12-10T08:05:09') + 0.9), '8:05:09 AM');
  assert.deepEqual([0, 6, 6.25, 12, 18, 24].map(h => T.hourLabel(h * 3600)), ['12 AM', '6 AM', '6:15 AM', '12 PM', '6 PM', '12 AM']);
});

test('today is the date on the wall, not in UTC', () => {
  assert.equal(T.today(new Date(2026, 11, 10, 0, 1)), '2026-12-10');
  assert.equal(T.today(new Date(2026, 11, 10, 23, 59)), '2026-12-10');
});

test('weeks of a month', () => {
  const december = weeks('2026-12');
  assert.deepEqual(december[0], [null, null, '2026-12-01', '2026-12-02', '2026-12-03', '2026-12-04', '2026-12-05'], 'from Sunday');
  assert.equal(december.length, 5);
  assert.equal(weeks('2026-02').length, 4);
  assert.equal(weeks('2024-02').flat().filter(Boolean).length, 29);
});

const options = { cams: [1, 2], today: '2026-12-15', pending: false };
const view = (states, more = {}, date = '2026-12-10') => dayView(date, { ...options, known: { [date]: states }, ...more });

test('only a day known to be empty is grey', () => {
  assert.deepEqual(view({ 1: 'no', 2: 'no' }), { look: 'no', selectable: false });
  assert.deepEqual(view({ 1: 'no', 2: 'yes' }), { look: 'yes', selectable: true });
  assert.deepEqual(view({ 1: 'yes', 2: 'unknown' }), { look: 'yes', selectable: true });
  assert.deepEqual(view({ 1: 'no', 2: 'unknown' }), { look: 'failed', selectable: true });
  assert.deepEqual(view({ 1: 'no', 2: 'unknown' }, { pending: true }), { look: 'loading', selectable: true });
  assert.deepEqual(view(undefined, { pending: true }), { look: 'loading', selectable: true });
  assert.deepEqual(view({ 1: 'no', 2: 'unknown' }, { cams: [1] }), { look: 'no', selectable: false });
});

test('days to come cannot be chosen unless the recorder is already there', () => {
  assert.deepEqual(view({ 1: 'unknown' }, {}, '2026-12-16'), { look: 'future', selectable: false });
  assert.deepEqual(view({ 1: 'yes' }, {}, '2026-12-16'), { look: 'yes', selectable: true });
});

test('the last answer stands while it is refreshed, but an old "none" does not outlive a failure', () => {
  const day = cameras => [{ date: 'd', cameras }];
  const known = merge({}, { pending: true, days: day({ 1: 'yes', 2: 'no', 3: 'unknown' }) });
  const lost = { 1: 'unknown', 2: 'unknown', 3: 'unknown' };
  assert.deepEqual(merge(known, { pending: true, days: day(lost) }).d, { 1: 'yes', 2: 'no', 3: 'unknown' });
  assert.deepEqual(merge(known, { pending: false, days: day(lost) }).d, { 1: 'yes', 2: 'unknown', 3: 'unknown' });
  assert.deepEqual(merge(known, { pending: true, days: day({ 1: 'no', 2: 'yes' }) }).d, { 1: 'no', 2: 'yes' });
  assert.equal(combine({}, [1]), 'unknown');
});

test('the first day shown is the latest with recordings, once that is certain', () => {
  const dates = ['2026-12-13', '2026-12-14', '2026-12-15', '2026-12-16'];
  const find = (states, pending = true) => latestDay(dates, { cams: [1], today: '2026-12-15', pending,
    known: Object.fromEntries(states.map((s, i) => [dates[i], { 1: s }])) });
  assert.equal(find(['yes', 'yes', 'no', 'unknown']), '2026-12-14');
  assert.equal(find(['yes', 'yes', 'unknown', 'no']), undefined);
  assert.equal(find(['yes', 'yes', 'unknown', 'no'], false), '2026-12-14');
  assert.equal(find(['no', 'no', 'no', 'no']), null);
});

const random = seed => () => (seed = (seed * 48271) % 2147483647) / 2147483647;
function busyDay(seed, count) {
  const next = random(seed);
  const starts = Array.from({ length: count }, () => Math.floor(next() * (DAY - 700))).sort((a, b) => a - b);
  return starts.map(start => ({ start, end: start + 5 + Math.floor(next() * next() * 600) }));
}

test('timeline targets are finger-sized, never overlap and lose nothing', () => {
  for (let seed = 1; seed < 60; seed++) {
    const list = busyDay(seed, seed * 3);
    for (const scale of [fit(328), fit(1200), fit(328) * 6, maxScale]) {
      const groups = layout(list, scale);
      assert.equal(groups.flatMap(g => g.items).length, list.length);
      groups.forEach((g, i) => {
        assert.ok(g.right - g.left >= TARGET - 1e-6);
        assert.ok(g.left >= -TARGET / 2 && g.right <= DAY * scale + TARGET / 2 + 1e-6);
        if (i) assert.ok(g.left >= groups[i - 1].right - 1e-6);
      });
    }
  }
});

test('zooming into groups ends with single recordings', () => {
  const list = busyDay(5, 60);
  let groups = layout(list, fit(328)), scale = fit(328), steps = 0;
  assert.ok(groups.length <= 9, 'a phone cannot show more');
  for (let g; (g = groups.find(x => x.items.length > 1)) && (scale = zoomInto(g, scale, 328) ?? 0); steps++) groups = layout(list, scale);
  assert.ok(steps < 12);
  assert.ok(groups.filter(g => g.items.length === 1).length > groups.length / 2);
  assert.equal(zoomInto(groups[0], maxScale, 328), null);
  assert.equal(clampScale(0, 328), fit(328));
});

test('a recording over midnight stays inside the day', () => {
  const [a, b] = layout([{ start: -300, end: 60 }, { start: DAY - 60, end: DAY + 500 }], fit(328));
  assert.deepEqual([a.from, a.to, b.from, b.to], [0, 60, DAY - 60, DAY]);
});

test('labels keep their distance', () => {
  for (const scale of [fit(328), fit(1200), 0.05, maxScale]) assert.ok(labelStep(scale) * 3600 * scale >= 64 || labelStep(scale) === 12);
  assert.equal(labelStep(fit(328)), 6);
});

test('credit runs ahead of what is shown, and stops while paused', () => {
  assert.equal(credit(0, false, 10), AHEAD);
  assert.equal(credit(3.04, false, AHEAD), 28);
  assert.equal(credit(3, true, 0), null);
  assert.equal(credit(1, false, 40), null, 'never takes credit back');
});

test('video time and recorder time, with a break', () => {
  const start = T.parse('2026-12-10T08:00:00'), times = new Times(start);
  times.mark(12, start + 72); // a minute is missing after 12 s
  assert.equal(times.toDvr(5), start + 5);
  assert.equal(times.toDvr(12), start + 72);
  assert.equal(times.toDvr(20), start + 80);
  assert.equal(times.toMedia(start + 80), 20);
  assert.equal(times.toMedia(start + 5), 5);
  assert.equal(times.toMedia(start + 40), 12, 'inside the break');
  assert.ok(isBuffered([[0, 10], [20, 30]], 25));
  assert.ok(!isBuffered([[0, 10], [20, 30]], 10));
});

test('only the newest seek wins', () => {
  let queue = new Map(), id = 0;
  const timers = { setTimeout: f => (queue.set(++id, f), id), clearTimeout: i => queue.delete(i) };
  const run = () => { const all = [...queue.values()]; queue.clear(); all.forEach(f => f()); };
  const opened = [];
  const seek = new LatestSeek((place, wanted) => opened.push({ place, wanted }), 150, timers);
  for (let i = 0; i < 20; i++) seek.to(i);
  run();
  assert.deepEqual(opened.map(o => o.place), [19], 'the ones between are never opened');
  assert.ok(opened[0].wanted());
  seek.to(50);
  assert.ok(!opened[0].wanted(), 'an answer to the old one comes too late');
  seek.now(60);
  run();
  assert.deepEqual(opened.map(o => o.place), [19, 60]);
  seek.cancel();
  assert.ok(!opened[1].wanted());
});

test('every error code of the API is explained', () => {
  for (const code of ['login_refused', 'unreachable', 'lost', 'failed', 'busy', 'empty', 'paused', 'bad_request']) assert.ok(ERRORS[code], code);
  assert.equal(explain('something new').title, ERRORS.failed[0]);
});

const job = more => ({ camera: 1, from: 100, to: 160, state: 'queued', error: null, retry_in: null, needs_attention: false, files: [], ...more });

test('every state of a save is put in words, and only one is called saved', () => {
  const says = more => S.describe(job(more));
  assert.equal(says({}).label, 'Waiting');
  assert.match(says({ error: 'growing' }).detail, /until the recording has ended/i);
  for (const state of ['fetching', 'uploading']) assert.equal(says({ state }).label, 'Sending');
  assert.equal(says({ state: 'saved', files: ['a'] }).label, 'Saved');
  assert.equal(says({ state: 'saved', files: ['a', 'b'] }).detail, 'In 2 parts.');
  assert.deepEqual(says({ state: 'saved', files: ['a'], missing: 12 }), { look: 'saved', label: 'Saved, with gaps', detail: 'The recorder has no video for about 12 s of it.' });
  assert.match(says({ state: 'saved', files: ['a', 'b'], missing: 200 }).detail, /about 3 min of it\. In 2 parts\./);
  assert.equal(says({ state: 'retrying', error: 'network', retry_in: 240 }).label, 'Trying again in 4 min');
  assert.equal(says({ state: 'retrying', error: 'network', retry_in: 5 }).label, 'Trying again shortly');
  assert.equal(says({ state: 'retrying', error: 'network', retry_in: 3600 }).label, 'Trying again in an hour');
  assert.match(says({ state: 'retrying', error: 'network', retry_in: 9, needs_attention: true }).detail, /more than a day/);
  assert.equal(says({ state: 'paused', error: 'signed_out' }).label, 'Waiting for Proton Drive');
  assert.match(says({ state: 'paused', error: 'full', retry_in: 3600 }).detail, /full/);
  assert.match(says({ state: 'failed', error: 'gone' }).detail, /no longer has/);
  assert.match(says({ state: 'cancelled', error: 'unknown' }).detail, /may have reached/);
  assert.equal(says({ state: 'cancelled' }).detail, '');
  // An error that this page has never heard of.
  assert.equal(says({ state: 'retrying', error: 'new', retry_in: 60 }).detail, '');
  for (const state of ['queued', 'fetching', 'uploading', 'retrying', 'paused', 'failed', 'cancelled']) {
    assert.doesNotMatch(says({ state }).label, /^saved/i);
    assert.notEqual(says({ state }).look, 'saved');
  }
});

test('a recording shows its own save, or that of a part', () => {
  const recording = { cam: 1, start: 100, end: 160 };
  const label = jobs => S.summary(recording, jobs)?.label;
  assert.equal(label([]), undefined);
  assert.equal(label([job({ camera: 2 }), job({ from: 160, to: 200 }), job({ state: 'cancelled' })]), undefined);
  assert.equal(label([job({ state: 'saved', files: ['a'] })]), 'Saved');
  assert.equal(label([job({ to: 130, state: 'saved', files: ['a'] })]), 'Part saved');
  assert.equal(label([job({ to: 130, state: 'saved', files: ['a'], missing: 3 })]), 'Part saved, with gaps');
  assert.equal(label([job({ to: 130 })]), 'Part: waiting');
  assert.equal(label([job({ state: 'saved', files: ['a'] }), job({ to: 130 })]), 'Saved');
});

test('the part to save keeps within the recording, and from 1 s to 15 min', () => {
  for (const total of [1, 2, 60, 900, 901, 7200]) {
    let part = { from: 0, to: Math.min(total, S.LONGEST) };
    for (let i = 0; i < 400; i++) {
      const value = (i * 7919) % (total + 40) - 20;
      part = S.trimTo(part, i % 3 ? 'to' : 'from', value, total);
      const long = part.to - part.from;
      assert.ok(part.from >= 0 && part.to <= total && long >= 1 && long <= S.LONGEST, `${JSON.stringify(part)} of ${total}`);
    }
  }
  assert.deepEqual(S.trimTo({ from: 0, to: 900 }, 'to', 1000, 7200), { from: 100, to: 1000 });
  assert.deepEqual(S.trimTo({ from: 10, to: 20 }, 'from', 30, 60), { from: 30, to: 31 });
});

test('each state of Proton says what to do about it', () => {
  for (const state of ['signed_out', 'unreachable', 'not_set_up']) assert.ok(S.connection(state).steps.length);
  for (const state of ['connected', 'checking', undefined]) assert.ok(S.connection(state).ok);
});

const camera = more => ({ id: 1, name: 'Gate', state: 'ok', watching: 0, streams: [], seen_ago: 20, picture_ago: 20, trouble: null, trouble_ago: null, ...more });
const part = more => ({ state: 'ok', ok_ago: 5, error: null, detail: null, retry_in: null, ...more });
const health = (more = {}) => ({
  recorder: { live: part(), recordings: part(), port: 9000, playing: 0, places: 3, ...more.recorder },
  cameras: more.cameras ?? [camera()],
  saves: { proton: 'connected', waiting: 0, needs_attention: 0, oldest_ago: null, last_saved_ago: null, ...more.saves },
});

test('lengths of time in words', () => {
  assert.deepEqual([0, 59, 60, 89, 90, 600, 3569, 3570, 7200, 86399, 86400, 260000].map(H.roughly),
    ['less than a minute', 'less than a minute', '1 minute', '1 minute', '2 minutes', '10 minutes', '59 minutes', '1 hour', '2 hours', '24 hours', '1 day', '3 days']);
  assert.deepEqual([3, 600].map(H.ago), ['just now', '10 minutes ago']);
});

test('nothing is a problem until something failed', () => {
  assert.deepEqual(H.problems(health()), []);
  const unused = part({ state: 'unknown', ok_ago: null });
  const fresh = health({ recorder: { live: unused, recordings: unused }, cameras: [camera({ state: 'unknown', seen_ago: null })], saves: { proton: 'not_set_up' } });
  assert.deepEqual(H.problems(fresh), []);
  assert.equal(H.recorderWords(fresh.recorder).label, 'Not used yet');
});

test('each problem is named once, in plain words', () => {
  const bad = camera({ state: 'trouble', name: '<b>x' });
  assert.deepEqual(H.problems(health({ cameras: [camera(), bad] })), ['<b>x: no picture']);
  assert.deepEqual(H.problems(health({ recorder: { live: part({ state: 'trouble' }) }, cameras: [bad] })), ['No live video']);
  const refused = part({ state: 'trouble', error: 'login_refused', retry_in: 50 });
  assert.equal(H.problems(health({ recorder: { recordings: refused } })).length, 1);
  assert.match(H.recorderWords(health({ recorder: { recordings: refused } }).recorder).detail, /just setup/);
  assert.deepEqual(H.problems(health({ saves: { proton: 'signed_out', needs_attention: 1 } })), ['Proton Drive: signed out', '1 save not working for more than a day']);
  assert.equal(H.problems(health({ saves: { proton: 'unreachable' } })).length, 1);
});

test('the queue in words', () => {
  assert.equal(H.savesWords(health().saves), '');
  assert.equal(H.savesWords({ waiting: 1, oldest_ago: 300, last_saved_ago: 7200 }), '1 save waiting, for 5 minutes. Last saved 2 hours ago.');
  assert.equal(H.savesWords({ waiting: 3, oldest_ago: 86400, last_saved_ago: null }), '3 saves waiting, the oldest for 1 day.');
});
