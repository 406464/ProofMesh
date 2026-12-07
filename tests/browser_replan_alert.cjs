const assert = require('node:assert/strict');
const fs = require('node:fs');
const {chromium} = require('playwright');
const {binary, local, protectedBase, admin} = JSON.parse(fs.readFileSync(0, 'utf8'));

async function check() {
  const browser = await chromium.launch({executablePath: binary});
  try {
    const page = await browser.newPage({reducedMotion: 'reduce'});
    await page.goto(local + '/live');
    const task = id => page.locator('#live-tasks button[data-task-id="' + id + '"]');
    const filter = page.locator('#needs-replan-filter');
    const alertButton = id => page.locator(id).getByRole('button', {name: '查看待重规划任务'});
    async function followAlert(id) {
      await alertButton(id).click();
      await page.waitForFunction(() => location.hash === '#live/task-progress' &&
        document.activeElement.id === 'task-progress' &&
        document.activeElement.getBoundingClientRect().top >= 0 &&
        document.activeElement.getBoundingClientRect().top < innerHeight &&
        document.querySelector('#task-progress-details').open &&
        document.querySelector('#needs-replan-filter').checked &&
        document.querySelectorAll('#live-tasks button').length === 1);
      assert(await task('blocked').isVisible());
      await filter.uncheck();
      assert(await task('open').isVisible());
    }
    await followAlert('#alerts');
    await followAlert('#alerts');
    await task('blocked').click();
    await page.locator('#workspace').waitFor();
    assert.equal(await page.locator('#tasks').inputValue(), 'blocked');

    const privateRequests = [];
    page.on('request', req => {
      const url = new URL(req.url());
      if (url.origin === protectedBase && /^\/api\/(health|verifiers|tasks)(\/|$)/.test(url.pathname))
        privateRequests.push(url.pathname);
    });
    await page.goto(protectedBase + '/live#workbench/blocked');
    await page.getByText('请输入有效的访问令牌以连接 Host', {exact: true}).waitFor();
    assert(await page.locator('#workspace').isHidden());
    assert.deepEqual(privateRequests, []);

    await page.locator('#token').fill(admin);
    await page.getByRole('button', {name: '连接', exact: true}).click();
    await page.locator('#workspace').waitFor();
    await page.goto(protectedBase + '/admin');
    await followAlert('#admin-alerts');
  } finally {
    await browser.close();
  }
}
check().catch(error => { console.error(error); process.exitCode = 1; });
