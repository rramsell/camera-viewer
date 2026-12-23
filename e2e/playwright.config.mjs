import { availableParallelism } from 'node:os';
import { defineConfig } from '@playwright/test';

const sizes = { small: [360, 800], phone: [390, 844], sideways: [844, 390], wide: [1280, 800] };
const project = (name, scheme) => ({
  name: `${name}-${scheme}`,
  // What does not depend on size or colours runs once, on a phone.
  grepInvert: name === 'phone' && scheme === 'dark' ? undefined : /@once/,
  use: {
    viewport: { width: sizes[name][0], height: sizes[name][1] },
    colorScheme: scheme,
    hasTouch: name !== 'wide',
    isMobile: name !== 'wide',
  },
});

export default defineConfig({
  testDir: 'tests',
  testMatch: process.env.SHOTS ? 'shots.mjs' : '*.spec.mjs',
  outputDir: 'results',
  globalSetup: './setup.mjs',
  fullyParallel: true,
  forbidOnly: true,
  retries: 0,
  // Each has its own server, browser page and ffmpeg.
  workers: Math.max(2, Math.min(10, Math.floor(availableParallelism() * 0.6))),
  timeout: 45_000,
  expect: { timeout: 10_000 },
  reporter: 'list',
  use: { browserName: 'chromium', ignoreHTTPSErrors: true, trace: 'off', locale: 'en-US', timezoneId: 'America/New_York' },
  projects: Object.keys(sizes).flatMap(name => [project(name, 'dark'), project(name, 'light')]),
});
