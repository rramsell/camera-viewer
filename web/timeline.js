// Where recordings go on the timeline. Most last seconds, which is a fraction of a
// pixel when a whole day fits on a phone, so those too close together to touch
// separately are joined into a group that opens up on zooming in.

export const DAY = 86400;
/** The least a finger can hit reliably, in pixels. */
export const TARGET = 44;
/** The closest zoom: an hour is this wide. */
const MAX_HOUR = 2400;

export const fit = width => width / DAY;
export const maxScale = MAX_HOUR / 3600;

/**
 * Groups recordings ({start, end}, in seconds from midnight, in order of start) at
 * `scale` pixels a second. Each group has a touchable span `left` to `right` that no
 * other overlaps, and `items`. Positions may be negative by up to half a target.
 */
export function layout(recordings, scale) {
  const groups = [];
  for (const r of recordings) {
    let g = place([r], scale);
    while (groups.length && groups.at(-1).right > g.left) g = place([...groups.pop().items, ...g.items], scale);
    groups.push(g);
  }
  return groups;
}

function place(items, scale) {
  const from = Math.max(0, items[0].start), to = Math.min(DAY, Math.max(...items.map(r => r.end)));
  const middle = (from + to) / 2 * scale, half = Math.max((to - from) * scale, TARGET) / 2;
  return { items, from, to, left: middle - half, right: middle + half };
}

/** The scale that spreads a group over most of the width, or null if already closest. */
export function zoomInto(group, scale, width) {
  const wanted = width * 0.7 / Math.max(group.to - group.from, 1);
  const next = Math.min(maxScale, Math.max(wanted, scale * 2));
  return next > scale * 1.01 ? next : null;
}

export const clampScale = (scale, width) => Math.min(maxScale, Math.max(fit(width), scale));

/** Hours between labels, so that they are never closer than `room` pixels. */
export function labelStep(scale, room = 56) {
  return [1 / 12, 1 / 4, 1 / 2, 1, 2, 3, 6, 12].find(h => h * 3600 * scale >= room) ?? 12;
}
