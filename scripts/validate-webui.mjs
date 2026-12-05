// Run after serve-webui-validation.py. This standalone Runtime fixture uses
// explicit approvals; the local Client product uses model-auto approvals instead.
// CAYW_WEB_VALIDATION_URL=http://127.0.0.1:PORT/ node scripts/validate-webui.mjs
// Provide Playwright in the host development environment.
import assert from 'node:assert/strict';
const { chromium } = await import(process.env.CAYW_PLAYWRIGHT_MODULE || 'playwright');
import { mkdir, writeFile } from 'node:fs/promises';
import { resolve } from 'node:path';

const url = process.env.CAYW_WEB_VALIDATION_URL;
if (!url || !/^http:\/\/127\.0\.0\.1:\d+\/$/.test(url)) throw new Error('Set CAYW_WEB_VALIDATION_URL to the local fixture URL.');
const output = resolve(process.env.CAYW_WEB_VALIDATION_OUT ?? 'webui-browser-evidence');
await mkdir(output, { recursive: false });
const browser = await chromium.launch();
const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
const page = await context.newPage();
const checks = [];
const errors = [];
const counts = { enqueues: 0, resumes: 0, approvals: 0 };
const eventReads = [];
page.on('pageerror', error => errors.push(error.message));
page.on('request', request => {
  if (!request.url().endsWith('/api/rpc')) return;
  const {method, params} = request.postDataJSON();
  if (method === 'task.enqueue') counts.enqueues++;
  if (method === 'task.resume') counts.resumes++;
  if (method === 'approval.reply') counts.approvals++;
  if (method === 'session.events') eventReads.push(params.after);
});
const summary = { url, started_utc: new Date().toISOString(), source: 'synthetic provider; actual Runtime/Luau/Host/WebUI', checks, counts, errors, passed: false };
try {
  await page.goto(url);
  await page.locator('#workspace').waitFor({ state: 'visible' });
  assert.equal(await page.locator('#web-token').count(), 0);
  checks.push('local_runtime_connect_without_browser_login');
  await page.locator('#session-label').fill('浏览器自动验收');
  await page.locator('#create-button').click();
  await page.locator('#session-title').filter({ hasText: '浏览器自动验收' }).waitFor();
  await page.getByLabel('发送消息', { exact: true }).fill('通过真实 Luau 写入并读取文件。');
  await page.keyboard.press('Control+Enter');
  const allowOnce = page.getByRole('button', { name: '允许一次', exact: true });
  for (const capability of ['fs.write', 'fs.read']) {
    await page.locator('.approval-question').filter({hasText: capability}).getByRole('button', { name: '允许一次', exact: true }).click();
  }
  await page.locator('#session-state').filter({ hasText: '就绪' }).waitFor({ timeout: 10000 });
  await page.locator('#messages .toolResult').filter({ hasText: 'headless runtime demo' }).first().waitFor();
  assert.deepEqual(counts, {enqueues: 1, resumes: 1, approvals: 2});
  checks.push('keyboard_send', 'two_explicit_browser_approvals', 'real_luau_file_result');
  assert(Number(await page.locator('#conversation').getAttribute('data-cursor')) > 0);
  await page.route('**/api/rpc', async route => {
    if (route.request().postDataJSON()?.method === 'session.events') await route.abort('connectionreset');
    else await route.continue();
  });
  await page.locator('#connection-status').filter({ hasText: '正在重连' }).waitFor({ timeout: 7000 });
  const failedAfter = eventReads.at(-1);
  assert(failedAfter > 0);
  const resumedResponse = page.waitForResponse(response => response.url().endsWith('/api/rpc') &&
    response.request().postDataJSON().method === 'session.events' && response.ok());
  await page.unroute('**/api/rpc');
  const resumed = await resumedResponse;
  assert.equal(resumed.request().postDataJSON().params.after, failedAfter);
  await page.locator('#connection-status').filter({ hasText: '已连接本机' }).waitFor({ timeout: 12000 });
  assert.deepEqual(counts, {enqueues: 1, resumes: 1, approvals: 2});
  checks.push('cursor_reconnect_without_prompt_replay');
  await page.locator('#session-label').fill('浏览器取消验收');
  await page.locator('#create-button').click();
  await page.locator('#session-title').filter({ hasText: '浏览器取消验收' }).waitFor();
  await page.getByLabel('发送消息', { exact: true }).fill('等待审批时取消');
  await page.getByRole('button', { name: '发送', exact: true }).click();
  await allowOnce.waitFor({ state: 'visible', timeout: 6000 });
  await page.locator('#cancel-button').click();
  await allowOnce.waitFor({ state: 'hidden', timeout: 6000 });
  assert.deepEqual(counts, {enqueues: 2, resumes: 2, approvals: 2});
  await page.waitForFunction(() => document.querySelector('#cancel-button').disabled);
  checks.push('cancel_while_awaiting_approval');
  await page.screenshot({ path: resolve(output, 'desktop.png'), fullPage: true });
  await page.setViewportSize({ width: 390, height: 844 });
  const layout = await page.evaluate(() => ({
    horizontalOverflow: document.documentElement.scrollWidth > innerWidth,
    storageEmpty: localStorage.length === 0 && sessionStorage.length === 0,
    tokenInputAbsent: !document.querySelector('#web-token'),
    tokenInUrl: location.search.length > 0,
    missingLabels: [...document.querySelectorAll('input,textarea')].filter(input => !input.labels?.length).map(input => input.id),
  }));
  summary.layout = layout;
  assert.deepEqual(layout, {horizontalOverflow: false, storageEmpty: true, tokenInputAbsent: true, tokenInUrl: false, missingLabels: []});
  checks.push('phone_layout', 'explicit_input_labels', 'no_browser_token_storage');
  await page.screenshot({ path: resolve(output, 'mobile.png'), fullPage: true });
  if (errors.length) throw new Error('unexpected page errors');
  summary.passed = true;
} catch (error) {
  summary.error = error.message;
  process.exitCode = 1;
} finally {
  summary.finished_utc = new Date().toISOString();
  await writeFile(resolve(output, 'summary.json'), `${JSON.stringify(summary, null, 2)}\n`);
  await browser.close();
  console.log(JSON.stringify(summary, null, 2));
}
