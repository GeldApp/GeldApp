import assert from 'node:assert/strict';
import { execFile, spawn } from 'node:child_process';
import { mkdir, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { promisify } from 'node:util';

const execFileAsync = promisify(execFile);
const passphrase = 'synthetic e2e passphrase';
const persistedNote = 'isolated native E2E save';

describe('native vault setup', () => {
  it('creates, saves, and locks a synthetic vault in the compiled app', async () => {
    await $('h1').waitForDisplayed({ timeout: 30_000 });
    const heading = await $('h1').getText();
    console.log('Native app initial screen:', heading, (await $('body').getText()).slice(0, 500));
    await browser.waitUntil(async () => (await $('h1').getText()).includes('Create your private vault.'), {
      timeout: 30_000,
      timeoutMsg: 'The compiled app did not reach the isolated vault setup screen.',
    });

    const passphraseFields = await $$('input[type="password"]');
    assert.equal(passphraseFields.length, 2, (await browser.getPageSource()).slice(0, 4_000));
    await passphraseFields[0].setValue(passphrase);
    await passphraseFields[1].setValue(passphrase);
    await $('button*=Create encrypted vault').click();

    await browser.waitUntil(async () => (await $('h1').getText()).includes('A little more clarity.'), {
      timeout: 60_000,
      timeoutMsg: 'The compiled app did not unlock after native vault creation.',
    });

    const appBinary = path.resolve('src-tauri/target/native-e2e/debug', process.platform === 'win32' ? 'geldapp.exe' : 'geldapp');
    for (const dismissal of process.platform === 'darwin' ? ['window', 'quit'] : ['window']) {
      const secondProcess = spawn(appBinary, [], {
        stdio: ['ignore', 'pipe', 'pipe'],
        env: { ...process.env, TAURI_WEBDRIVER_PORT: '4446' },
      });
      let output = '';
      for (const stream of [secondProcess.stdout, secondProcess.stderr]) {
        stream.setEncoding('utf8');
        stream.on('data', (chunk) => { output = `${output}${chunk}`.slice(-8_000); });
      }
      const exited = new Promise((resolve) => {
        secondProcess.once('error', (error) => resolve({ error }));
        secondProcess.once('close', (code, signal) => resolve({ code, signal }));
      });
      let processResult;
      try {
        const base = 'http://127.0.0.1:4446';
        const request = async (route, method = 'GET', body) => {
          const response = await fetch(`${base}${route}`, {
            method,
            headers: { 'content-type': 'application/json' },
            body: body === undefined ? undefined : JSON.stringify(body),
            signal: AbortSignal.timeout(15_000),
          });
          const result = await response.json();
          if (!response.ok) {
            const error = new Error(`WebDriver ${method} ${route}: ${JSON.stringify(result)}`);
            error.webdriverError = result.value?.error;
            throw error;
          }
          return result.value;
        };
        await browser.waitUntil(async () => {
          try {
            return (await fetch(`${base}/status`, { signal: AbortSignal.timeout(1000) })).ok;
          } catch {
            return false;
          }
        }, { timeout: 15_000, timeoutMsg: `Second process WebDriver did not start: ${output}` });

        const session = await request('/session', 'POST', { capabilities: {} });
        const root = `/session/${session.sessionId}`;
        assert.deepEqual(await request(`${root}/window/handles`), ['startup-error'], 'the second process must not create a main window');
        let headingId;
        await browser.waitUntil(async () => {
          try {
            const heading = await request(`${root}/element`, 'POST', { using: 'css selector', value: 'h1' });
            headingId = heading['element-6066-11e4-a52e-4f735466cecf'];
            return await request(`${root}/element/${headingId}/displayed`);
          } catch (error) {
            if (error.webdriverError === 'no such element' || error.webdriverError === 'stale element reference') return false;
            throw error;
          }
        }, { timeout: 15_000, timeoutMsg: 'The startup error heading did not become visible' });
        assert.equal(await request(`${root}/element/${headingId}/text`), 'Unable to open your vault');
        const body = await request(`${root}/element`, 'POST', { using: 'css selector', value: 'body' });
        const bodyId = body['element-6066-11e4-a52e-4f735466cecf'];
        assert.match(await request(`${root}/element/${bodyId}/text`), /Another GeldApp process may already have this vault open/);
        const screenshot = await request(`${root}/screenshot`);
        const logDir = process.env.GELDAPP_E2E_LOG_DIR ?? path.join(os.tmpdir(), 'geldapp-wdio-e2e-logs');
        await mkdir(logDir, { recursive: true });
        await writeFile(path.join(logDir, 'startup-error.png'), Buffer.from(screenshot, 'base64'));

        if (dismissal === 'window') {
          await delay(9_000);
          assert.equal(secondProcess.exitCode, null, 'the startup error must remain open until dismissed');
          // The process may exit before the WebDriver close request can receive its response.
          const closeRequest = request(`${root}/window`, 'DELETE').catch((error) => error);
          processResult = await Promise.race([exited, delay(10_000).then(() => null)]);
          await closeRequest;
        } else {
          // NSRunningApplication.terminate sends the same native termination request as Quit.
          const script = `ObjC.import('AppKit'); $.NSRunningApplication.runningApplicationWithProcessIdentifier(${secondProcess.pid}).terminate`;
          const result = await execFileAsync('osascript', ['-l', 'JavaScript', '-e', script], { timeout: 10_000 });
          assert.equal(result.stdout.trim(), 'true', 'the native Quit request must be accepted');
          processResult = await Promise.race([exited, delay(10_000).then(() => null)]);
        }
        assert.notEqual(processResult, null, 'dismissing the startup error must exit the second process');
        assert.equal(processResult.error, undefined, `could not launch second app process: ${processResult.error?.message}`);
        assert.equal(processResult.signal, null, 'the second app must not terminate from a signal');
        assert.equal(processResult.code, 1, 'the second app must exit with the controlled startup error code');
        assert.match(output, /Another GeldApp process already owns this vault/, 'second process must fail specifically on the held vault lock');
        assert.match(output, /GELDAPP_E2E phase=startup-error-window/, 'the lock failure must display the startup error window');
        assert.doesNotMatch(output, /GELDAPP_E2E phase=vault-session-open/, 'the second process must never open the vault');
      } finally {
        if (secondProcess.exitCode === null && secondProcess.signalCode === null) {
          secondProcess.kill();
          await exited;
        }
      }
    }
    await $('button*=Transactions').click();
    await $('button*=REWE').click();
    await $('textarea').setValue(persistedNote);
    await $('button=Done').click();

    await $('button*=Settings').click();
    await $('button*=Lock vault').click();
    await browser.waitUntil(async () => (await $('h1').getText()).includes('Welcome back.'), {
      timeout: 30_000,
      timeoutMsg: 'The app did not save and lock through the native vault flow.',
    });
  });
});
