import assert from 'node:assert/strict';
import { resolve } from 'node:path';
import { videos } from './recording-browser.mjs';
import { checkAccessibility } from './accessibility.mjs';

const revision = 'b01dcafe01234567';
const stamp = '7c'.repeat(32);

export function servePreview(route, segments, params) {
  const ids = params.get('ids')?.split(',') ?? [];
  const all = params.get('all') === 'true';
  const selected = segments.filter(item => ids.includes(String(item.index)) !== all);
  const options = ['video', 'front', 'wide', 'rlog', 'driver', 'qlog'].map(kind => {
    const missing = selected.filter(item => kind === 'driver' || (kind === 'wide' && item.index === 2))
      .map(item => item.index);
    const files = selected.length - missing.length;
    return { kind, files, missing, bytes: files * 1024 };
  });
  return route.fulfill({ json: { selected: selected.length, stamp, options } });
}

async function verifyLink(link, route, ids, kinds, all = false) {
  const url = new URL(await link.getAttribute('href'), 'http://localhost');
  assert.equal(url.pathname, '/api/v1/logs/routes/' + route + '/download');
  assert.deepEqual(Object.fromEntries(url.searchParams), { revision, all: String(all), ids, kinds, stamp });
  assert.equal(await link.getAttribute('download'), '');
}

async function close(page, dialog) {
  await page.keyboard.press('Escape');
  await dialog.waitFor({ state: 'detached' });
}

async function checkBlackbox(page, dialog, segment) {
  const sources = '**/api/v1/logs/segments/' + segment + '/sources';
  const exportUrl = '**/api/v1/logs/segments/' + segment + '/blackbox';
  const requests = [];
  const name = '2026-12-30_081523_ecamera_blackbox.mp4';
  await page.route(sources, route => route.fulfill({ json: { segment, index: 0, files: [
    { kind: 'front', name: 'fcamera.hevc', format: 'hevc', size: 1024 },
    { kind: 'wide', name: 'ecamera.hevc', format: 'hevc', size: 1024 },
    { kind: 'driver', name: 'dcamera.hevc', format: 'hevc', size: 1024 },
  ] } }));
  await page.route(exportUrl, route => {
    assert.equal(route.request().method(), 'POST');
    requests.push(route.request().postDataJSON());
    if (requests.length === 1) return route.fulfill({ status: 409 });
    return route.fulfill({ body: videos().mp4, contentType: 'video/mp4',
      headers: { 'Content-Disposition': 'attachment; filename="' + name + '"' } });
  });
  try {
    await dialog.getByRole('button', { name: /블랙박스|Blackbox|行车记录仪/ }).click();
    const [camera, corner] = [0, 1].map(i => dialog.getByRole('combobox').nth(i));
    await camera.waitFor();
    assert.equal(await camera.getAttribute('data-value'), 'fcamera');
    assert.equal(await corner.getAttribute('data-value'), 'bottom_right');
    await checkAccessibility(page);
    assert.deepEqual(requests, []);
    const convert = dialog.locator('.cw-dialog__foot button.cw-btn--primary');
    await convert.click();
    await dialog.getByRole('alert').waitFor();
    assert.deepEqual(requests, [{ camera: 'fcamera', corner: 'bottom_right' }]);
    const options = dialog.locator('[role=listbox][data-open]').getByRole('option');
    await camera.click();
    assert.equal(await options.count(), 2);
    await options.nth(1).click();
    await corner.click();
    assert.equal(await options.count(), 3);
    await options.nth(2).click();
    await convert.click();
    const file = dialog.locator('a[download]');
    await file.waitFor();
    assert.deepEqual(requests[1], { camera: 'ecamera', corner: 'top_left' });
    assert.equal(await file.getAttribute('download'), name);
    assert.match(await file.getAttribute('href'), /^blob:/);
  } finally {
    await page.unroute(sources);
    await page.unroute(exportUrl);
  }
}

export async function checkDownloads(page, card, check, route) {
  const button = card.locator('button.logs-selection__download');
  const dialog = page.locator('dialog.log-download');
  const action = dialog.locator('.cw-dialog__foot a[download]');
  const boxes = dialog.getByRole('checkbox');
  const width = page.viewportSize().width;
  await check(2).press('Space');
  await button.click();
  await action.waitFor();
  assert.equal(await boxes.count(), 3);
  for (const box of await boxes.all()) assert.ok(await box.isChecked());
  await verifyLink(action, route, '0,2', 'front,wide,rlog');
  assert.match(await dialog.locator('.log-download__summary').innerText(), /2.*5.*5\.0 KB/);
  assert.equal(await dialog.locator('.log-download__single').count(), 0);
  assert.equal(await dialog.getByRole('button', { name: /블랙박스|Blackbox|行车记录仪/ }).count(), 0);
  assert.equal(await dialog.locator('.cw-checkbox__desc').count(), 1, 'only the wide camera is missing');
  await checkAccessibility(page);
  assert.ok(await dialog.evaluate(el => [el, el.querySelector('.cw-dialog__body'), el.querySelector('.cw-dialog__foot')]
    .every(node => node.scrollWidth <= node.clientWidth + 1)), 'download dialog horizontal overflow');
  if (process.env.CARROT_SCREENSHOTS) await page.screenshot({
    path: resolve(process.env.CARROT_SCREENSHOTS, 'download-' + width + '.png'), animations: 'disabled',
  });
  await boxes.nth(1).press('Space');
  await verifyLink(action, route, '0,2', 'front,rlog');
  await boxes.nth(0).press('Space');
  await boxes.nth(2).press('Space');
  await dialog.locator('.cw-dialog__foot button:disabled').waitFor();
  await close(page, dialog);
  await check(2).press('Space');
  await card.locator('.logs-segment-tile .cw-action-menu__trigger').first().click();
  await page.getByRole('menuitem', { name: /^(다운로드|Download|下载)$/ }).click();
  await dialog.locator('.log-download__single summary').click();
  await verifyLink(dialog.locator('[data-download-kind="video"]'), route, '0', 'video');
  assert.equal(await dialog.locator('.log-download__single button:disabled').count(), 1);
  await checkBlackbox(page, dialog, route + '--0');
  await close(page, dialog);
  await button.press('Enter');
  // The link closes the dialog only after the browser has taken the download, and the job of the checks is done.
  await page.evaluate(() => window.addEventListener('click', event => {
    if (event.target.closest('a[download]')) event.preventDefault();
  }, { once: true }));
  await action.click();
  await dialog.waitFor({ state: 'detached' });
  assert.ok(!await check(0).isChecked());
  assert.ok(await button.isDisabled());
  await check(0).press('Space');
}

export async function checkExcluded(page, card, check, route) {
  await check(42).press('Space');
  await card.locator('button.logs-selection__download').click();
  const dialog = page.locator('dialog.log-download');
  await verifyLink(dialog.locator('.cw-dialog__foot a[download]'), route, '42', 'front,wide,rlog', true);
  await close(page, dialog);
  await check(42).press('Space');
}
