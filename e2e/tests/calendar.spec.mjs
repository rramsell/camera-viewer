import { DAY, expect, test } from '../fixtures.mjs';

const date = (page, d) => page.locator(`.date[data-date="${d}"]`);
const settled = page => expect(page.locator('.date[data-look=loading]')).toHaveCount(0, { timeout: 20_000 });

test('opens at the latest day, and grey days cannot be chosen @once', async ({ page, open }) => {
  await open('/recordings');
  await expect(page).toHaveURL(/date=2026-12-15/);
  await settled(page);
  for (const [d, look] of [['2026-12-04', 'no'], ['2026-12-05', 'no'], ['2026-12-16', 'future']]) {
    await expect(date(page, d)).toHaveAttribute('data-look', look);
    await expect(date(page, d)).toBeDisabled();
    await date(page, d).click({ force: true });
  }
  await expect(page).toHaveURL(/date=2026-12-15/);
  await date(page, DAY).click();
  await expect(page).toHaveURL(new RegExp(`date=${DAY}`));
  await expect(page.locator('#date')).toHaveText('Thursday 10 December');
});

test('days still loading and days that failed are never grey @once', async ({ page, open, server }) => {
  await server.tell({ search: 'slow' });
  await open(`/recordings?date=${DAY}`);
  await expect(date(page, '2026-12-05')).toHaveAttribute('data-look', 'loading');
  await expect(date(page, '2026-12-05')).toBeEnabled();
  await server.tell({ search: 'refuse' });
  await settled(page);
  await expect(page.locator('#month-note .problem')).toBeVisible();
  for (const look of await page.locator('.date').evaluateAll(all => all.filter(d => d.dataset.date <= '2026-12-03').map(d => [d.dataset.look, d.disabled]))) {
    expect(look).toEqual(['failed', false]);
  }
  await server.tell({ search: 'normal' });
  // A failed search is not repeated for 10 s; the page asks again by itself after that.
  await expect(date(page, '2026-12-05')).toHaveAttribute('data-look', 'no', { timeout: 30_000 });
  await expect(page.locator('#month-note')).toBeHidden();
});

test('camera filter changes the calendar, timeline and list @once', async ({ page, open, server }) => {
  await server.tell({ recordings: [[1, `${DAY}T08:00:00`, `${DAY}T08:00:30`], [2, '2026-12-08T09:00:00', '2026-12-08T09:00:30']] });
  await open(`/recordings?date=${DAY}`);
  await settled(page);
  await expect(date(page, '2026-12-08')).toBeEnabled();
  await page.locator('.chip', { hasText: 'Front door' }).click();
  await expect(date(page, '2026-12-08')).toBeDisabled();
  await page.locator('.chip', { hasText: 'Courtyard' }).click();
  await expect(date(page, '2026-12-08')).toBeEnabled();
  await expect(page.locator('.empty')).toHaveText('Courtyard has no recordings on this day.');
  await page.reload();
  await expect(page.locator('.chip[aria-pressed=true]')).toHaveText('Courtyard');
});

test('groups on the timeline open up to single recordings @once', async ({ page, open }) => {
  await open(`/recordings?date=${DAY}`);
  await settled(page);
  const sizes = () => page.locator('.mark').evaluateAll(all => all.map(m => m.getBoundingClientRect()).map(r => [r.width, r.height]));
  for (const [w, h] of await sizes()) expect(Math.min(w, h)).toBeGreaterThanOrEqual(43.9);
  const group = page.locator('.mark.group').first();
  for (let i = 0; i < 12 && await group.count(); i++) await group.click();
  await expect(page.locator('.mark.group')).toHaveCount(0);
  await expect(page.locator('.mark')).toHaveCount(13);
  await page.locator('.mark').first().click();
  await expect(page).toHaveURL(new RegExp(`play=1@${DAY}T08:00:00`));
});

for (const timezoneId of ['Pacific/Apia', 'America/Los_Angeles', 'Asia/Kathmandu', 'UTC']) {
  test.describe(() => {
    test.use({ timezoneId });
    test(`recorder times are the same in ${timezoneId} @once`, async ({ page, open }) => {
      await open(`/recordings?date=${DAY}`);
      await expect(page.locator('#date')).toHaveText('Thursday 10 December');
      await expect(page.locator('.recording time').first()).toHaveText('08:00:00');
      await expect(page.locator('.recording time').last()).toHaveText('17:30:40'.replace('40', '00'));
    });
  });
}
