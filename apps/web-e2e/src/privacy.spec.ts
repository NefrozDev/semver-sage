import { expect, test } from '@playwright/test';
import { mockApi } from './support/mock-api';
import { openScreen, screens } from './support/screens';

// A request to another origin hands it the visitor's IP address: fonts from Google did, without
// consent. The page may link elsewhere (docs, the terms), but loads nothing from anywhere else.
test.describe('every screen loads only from the app itself', () => {
  for (const screen of screens) {
    test(screen.name, async ({ page, baseURL }) => {
      const origins = new Set<string>();
      page.on('request', (request) => {
        const url = new URL(request.url());
        if (/^(https?|wss?):$/.test(url.protocol)) origins.add(url.origin);
      });

      await openScreen(page, screen);
      await page.evaluate(() => document.fonts.ready.then(() => undefined));

      expect([...origins]).toEqual([new URL(baseURL ?? '').origin]);
    });
  }
});

test('serves its own fonts, in every weight the page uses', async ({ page, baseURL }) => {
  const fonts: { url: string; status: number }[] = [];
  page.on('response', (response) => {
    if (response.request().resourceType() === 'font') fonts.push({ url: response.url(), status: response.status() });
  });
  await mockApi(page);
  await page.goto('/');

  // document.fonts.load() fetches the faces matching each style, and finds none without @font-face.
  const faces = await page.evaluate(() =>
    Promise.all(
      [
        '500 28px "Fraunces Variable"',
        '600 34px "Fraunces Variable"',
        '400 16px "Inter Variable"',
        '700 16px "Inter Variable"',
        '400 14px "JetBrains Mono"',
      ].map(async (font) => (await document.fonts.load(font, 'Ab')).length),
    ),
  );

  expect(faces.every((count) => count > 0), `faces per style: ${faces.join(', ')}`).toBe(true);
  expect(fonts.length).toBeGreaterThanOrEqual(3);
  for (const font of fonts) {
    expect(font.url.startsWith(`${baseURL}/media/`), font.url).toBe(true);
    expect(font.status, font.url).toBe(200);
  }
});
