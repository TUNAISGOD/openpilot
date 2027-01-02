import assert from 'node:assert/strict';
import { resolve } from 'node:path';
import { driveLayoutCopy } from '../apps/web/src/shared/lib/drive-copy/index.ts';

// The demo has no live stream. Exercise the loaded drive styles with all three touch targets.
export async function checkRoadControls(page) {
  const measurements = await page.evaluate(() => {
    const host = document.createElement('div');
    host.style.cssText = 'position:fixed; visibility:hidden; inset:0; pointer-events:none';
    host.innerHTML = `<div class="drive-workspace__slot" data-slot="area1">
      <div class="device-pane" style="position:absolute; inset:0">
        <div class="drive-road__controls">
          ${'<button class="cw-icon-btn cw-icon-btn--floating"></button>'.repeat(3)}
        </div>
      </div>
    </div>`;
    document.body.append(host);
    try {
      const slot = host.firstElementChild;
      const controls = slot.querySelector('.drive-road__controls');
      const rem = parseFloat(getComputedStyle(document.documentElement).fontSize);
      return [[960, 36], [480, 24], [480, 23], [400, 16], [400, 15], [320, 12], [154, 12], [153, 12], [132, 12], [120, 12]]
        .map(([width, rows], index) => {
          host.className = index ? 'drive-workspace__slots--split drive-workspace__slots--horizontal' : '';
          slot.style.cssText = `width:${width}px;height:${rows}rem;position:relative`;
          const style = getComputedStyle(controls);
          const box = controls.getBoundingClientRect();
          const pane = slot.getBoundingClientRect();
          return { width, rows, rem, height: pane.height, direction: style.flexDirection,
            top: box.top - pane.top, left: box.left - pane.left, end: pane.right - box.right,
            controlHeight: box.height, margin: parseFloat(style.marginInlineEnd) };
        });
    } finally {
      host.remove();
    }
  });
  for (const sample of measurements) {
    const { width, rows, rem, height, direction, top, left, end, margin } = sample;
    const label = JSON.stringify(sample);
    assert.equal(direction, rows <= 23 ? 'row-reverse' : 'column', label);
    if (rows > 15) {
      // Space for the carrot mark and both ComputeBadge lines at minimum HUD scale.
      assert.ok(Math.abs(top - Math.max(height * 0.31, 6 * rem)) < 0.1, label);
      assert.equal(margin, 0, label);
    } else {
      assert.ok(Math.abs(top - Math.max(22, height * 0.2)) < 0.1, label);
      assert.equal(sample.controlHeight, width < 154 ? 88 : 44, label);
      assert.equal(margin, Math.min(13.5 * rem, Math.max(0, width - 154)), label);
    }
    assert.ok(left >= 0, label);
    if (width < 960) assert.ok(end >= 22 + margin, label);
  }
  return measurements;
}

export async function checkDrive(page, base, checkAccessibility) {
  const viewport = page.viewportSize();
  await page.goto(base + '/drive');
  const workspace = page.locator('.drive-workspace');
  const pane = page.locator('[data-slot=area1]');
  const expanded = page.locator('.drive-workspace[data-fullscreen=true]');
  const dialog = page.locator('.drive-layout-dialog[open]');
  const copy = driveLayoutCopy[await page.locator('html').getAttribute('lang')];
  const open = async () => {
    const handle = page.locator('.drive-dock-wrap[data-collapsed=true] .drive-dock-handle');
    if (await handle.isVisible()) await handle.click();
    await page.locator('.drive-dock__btn--layout').click();
    await dialog.waitFor();
  };
  await pane.waitFor();
  await checkRoadControls(page);
  await pane.getByText('Vision', { exact: true }).waitFor();
  assert.equal(await workspace.locator('[data-demo]').count(), 0);
  await checkAccessibility();
  await page.goto(base + '/drive?panel=layout');
  await dialog.waitFor();
  await page.keyboard.press('Escape');
  await dialog.waitFor({ state: 'hidden' });
  await page.waitForURL(base + '/drive');
  await open();
  await dialog.getByRole('button', { name: copy.driveLayoutModeSplit, exact: true }).click();
  await dialog.locator('.drive-layout__field--2 [role=combobox]').click();
  await page.getByRole('option', { name: copy.driveContentInsights }).click();
  await checkAccessibility();
  await page.keyboard.press('Escape');
  await dialog.waitFor({ state: 'hidden' });
  await page.locator('[data-slot=area2] .drive-insights').waitFor();
  const divider = page.locator('.drive-divider');
  await divider.press('Home');
  await page.locator('.drive-divider[aria-valuenow="30"]').waitFor();
  await divider.press('End');
  await page.locator('.drive-divider[aria-valuenow="70"]').waitFor();
  assert.equal(await expanded.count(), 0);
  await divider.press(await divider.getAttribute('aria-orientation') === 'horizontal' ? 'ArrowUp' : 'ArrowLeft');
  await page.locator('.drive-divider[aria-valuenow="65"]').waitFor();
  await checkAccessibility();
  if (process.env.CARROT_SCREENSHOTS) {
    await page.screenshot({ path: resolve(process.env.CARROT_SCREENSHOTS, 'drive-' + viewport.width + '.png'), animations: 'disabled' });
  }
  if (viewport.width === 320) await pane.tap();
  else await pane.click();
  await expanded.waitFor();
  assert.equal(await expanded.locator('[data-slot]').count(), 2);
  await open();
  await page.goBack();
  await dialog.waitFor({ state: 'hidden' });
  await expanded.waitFor();
  await page.goBack();
  await expanded.waitFor({ state: 'hidden' });
  await page.waitForURL(base + '/drive');
  await page.setViewportSize({ width: viewport.height, height: viewport.width });
  await page.locator('.drive-workspace[data-mode=area_1]').waitFor();
  await page.setViewportSize(viewport);
  await page.locator('.drive-divider[aria-valuenow="65"]').waitFor();
  await page.locator('.drive-fullscreen-toggle').press('Enter');
  await expanded.waitFor();
  await page.keyboard.press('Escape');
  await expanded.waitFor({ state: 'hidden' });
  await page.locator('nav a[href="/logs"]:visible').click();
  await page.locator('nav a[href="/drive"]:visible').click();
  await page.locator('.drive-divider[aria-valuenow="65"]').waitFor();
}
