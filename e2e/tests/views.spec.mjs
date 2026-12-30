// The views at every size, dark and light.
import { AxeBuilder } from '@axe-core/playwright';
import { DAY, HTML_NAME, PLAY, expect, playing, shownTime, test, video } from '../fixtures.mjs';

const live = page => expect(page.locator('#stage')).toHaveAttribute('data-state', 'playing');
const settled = page => expect(page.locator('.date[data-look=loading]')).toHaveCount(0);

async function accessible(page) {
  const { violations } = await new AxeBuilder({ page }).analyze();
  expect(violations.map(v => `${v.id}: ${v.nodes.map(n => n.target).join(', ')}`)).toEqual([]);
  // What a finger has to hit, and nothing wider than the screen.
  const problems = await page.evaluate(() => {
    const small = [...document.querySelectorAll('button, .nav a, input[type=range]')].filter(b => {
      const { width, height } = b.getBoundingClientRect();
      const extra = b.closest('.quality') ? 8 : 0;
      return b.checkVisibility() && (width < 39.5 || height + extra < 39.5);
    }).map(b => b.id || b.className || b.textContent);
    if (document.documentElement.scrollWidth > innerWidth) small.push(`page is ${document.documentElement.scrollWidth} wide`);
    return small;
  });
  expect(problems).toEqual([]);
}

test('sign-in, and signing in opens live view', async ({ page, server }) => {
  await page.goto(server.url);
  await expect(page).toHaveURL(/\/login$/);
  await accessible(page);
  await page.fill('#pw', 'wrong');
  await page.click('button[type=submit]');
  await expect(page.locator('.err')).toBeVisible();
  await accessible(page);
  await page.fill('#pw', server.password);
  await page.click('button[type=submit]');
  await expect(page).toHaveURL(`${server.url}/`);
  await expect(page.locator('.nav [aria-current]')).toHaveText('Live');
  await live(page);
});

test('live view', async ({ page, open }) => {
  await open();
  await live(page);
  await accessible(page);
  await page.locator('.camera').nth(2).click();
  await expect(page.locator('#live-name')).toHaveText('Garden');
  await live(page);
});

test('recordings, timeline and player', async ({ page, open }) => {
  await open(`/recordings?date=${DAY}`);
  await settled(page);
  await expect(page.locator('.recording')).toHaveCount(13);
  await accessible(page);
  await page.locator('.recording').first().click();
  await playing(page);
  await accessible(page);
  expect(await page.locator('#stamp').textContent()).toMatch(/^Dec 10, 2026, 8:00:0\d AM$/);
});

test('admin', async ({ page, open }) => {
  await open('/admin', { now: null });
  await expect(page.locator('.device')).toHaveCount(1);
  await expect(page.locator('.part')).toHaveCount(6);
  await accessible(page);
  for (const summary of await page.locator('.details summary').all()) await summary.click();
  await accessible(page);
  await page.locator('[data-key=rename-1]').click();
  await expect(page.locator('#ask')).toBeVisible();
  await accessible(page);
});

test('empty, failed and refused', async ({ page, open, server }) => {
  await server.tell({ refused_days: [DAY] });
  await open(`/recordings?date=${DAY}`);
  await expect(page.locator('#day-notes .problem')).toBeVisible();
  await accessible(page);
  await server.tell({ busy: true, refused_days: [] });
  await page.locator('#day-notes button').click();
  // It is tried again by itself once the server allows it.
  await expect(page.locator('.recording')).toHaveCount(13, { timeout: 20_000 });
  await page.locator('.recording').first().click();
  await expect(page.locator('#player-veil .problem')).toHaveAttribute('data-code', 'busy');
  await accessible(page);
});

test('keyboard only', async ({ page, open }) => {
  await open('/');
  await live(page);
  const tabTo = async selector => {
    for (let i = 0; i < 60; i++) {
      if (await page.evaluate(s => document.activeElement?.matches(s), selector)) return;
      await page.keyboard.press('Tab');
    }
    throw new Error(`Tab never reaches ${selector}`);
  };
  await tabTo('[data-view=recordings]');
  await page.keyboard.press('Enter');
  await settled(page);
  await tabTo('.date:enabled');
  await page.keyboard.press('ArrowRight');
  await expect(page.locator('.date[data-date="2026-12-02"]')).toBeFocused();
  await page.keyboard.press('ArrowRight');
  await page.keyboard.press('ArrowRight');
  await expect(page.locator('.date[data-date="2026-12-06"]'), 'passes over grey days').toBeFocused();
  await page.keyboard.press('ArrowDown');
  await page.keyboard.press('Enter');
  await expect(page.locator('#date')).toHaveText('Sunday, December 13');
  await expect(page.locator('.date[data-date="2026-12-13"]')).toBeFocused();
  // Until the day has loaded there is nothing in the list to reach.
  await expect(page.locator('.recording').first()).toBeVisible();
  await tabTo('.recording');
  await page.keyboard.press('Enter');
  await playing(page);
  await page.keyboard.press('k');
  await expect.poll(() => video(page).evaluate(v => v.paused)).toBe(true);
  await page.keyboard.press('Escape');
  await expect(page.locator('#player')).toBeHidden();
});

test.describe('hostile names @once', () => {
  test.use({ names: `1=${HTML_NAME},2=</script><script>alert(2)</script>` });
  test('are shown as text', async ({ page, open }) => {
    await open('/');
    await live(page);
    await expect(page.locator('#live-name')).toHaveText(HTML_NAME);
    await expect(page.locator('.camera .name').nth(1)).toHaveText('</script><script>alert(2)</script>');
    await page.goto(new URL(PLAY, page.url()).href);
    await playing(page);
    await expect(page.locator('#player-name')).toHaveText(HTML_NAME);
    await expect(page.locator('.chip').nth(1)).toHaveText(HTML_NAME);
    expect(await page.locator('main img[src=x]').count()).toBe(0);
    expect(await shownTime(page)).toBeGreaterThanOrEqual(8 * 3600);
  });
});
