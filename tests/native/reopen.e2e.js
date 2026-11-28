import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';

const passphrase = 'synthetic e2e passphrase';
const persistedNote = 'isolated native E2E save';

async function nativeInvoke(command, args = {}) {
  return browser.execute(
    async (name, payload) => window.__TAURI__.core.invoke(name, payload),
    command,
    args,
  );
}

describe('native vault restart', () => {
  it('rejects a wrong passphrase, then reopens the saved ledger', async () => {
    await browser.waitUntil(async () => (await $('h1').getText()).includes('Welcome back.'), {
      timeout: 30_000,
      timeoutMsg: 'The persisted test vault did not survive app restart.',
    });

    let field = await $('input[type="password"]');
    await field.setValue('deliberately wrong synthetic passphrase');
    await $('button*=Unlock vault').click();
    const error = await $('p[role="alert"]');
    await error.waitForDisplayed({ timeout: 30_000 });
    assert.match(await error.getText(), /Could not unlock vault|authentication failed/i);
    assert.ok((await $('h1').getText()).includes('Welcome back.'), 'wrong passphrase must keep the app locked');

    field = await $('input[type="password"]');
    await field.setValue(passphrase);
    await $('button*=Unlock vault').click();
    await browser.waitUntil(async () => (await $('h1').getText()).includes('A little more clarity.'), {
      timeout: 60_000,
      timeoutMsg: 'The correct passphrase did not reopen the encrypted ledger.',
    });
    await $('button*=REWE').click();
    assert.equal(await $('.modal p').getText(), persistedNote, 'the changed synthetic note was not restored');

    await $('button=Done').click();
    const beforeLifecycle = await nativeInvoke('vault_status');
    await nativeInvoke('e2e_os_event', { reason: 'sleep', active: false });
    await browser.waitUntil(async () => (await $('h1').getText()).includes('Welcome back.'), {
      timeout: 30_000,
      timeoutMsg: 'A synthetic native sleep event did not clear the unlocked workspace.',
    });

    const staleSaveError = await browser.execute(async (generation) => {
      try {
        await window.__TAURI__.core.invoke('save_ledger', {
          generation,
          data: '{"version":1,"accounts":[],"transactions":[],"budgets":[],"drafts":[]}',
        });
        return '';
      } catch (error) {
        return String(error);
      }
    }, beforeLifecycle.generation);
    assert.match(staleSaveError, /session changed|locked/i, 'a pre-lock save generation must be rejected');

    await nativeInvoke('e2e_os_event', { reason: 'session-lock', active: false });
    await nativeInvoke('e2e_os_event', { reason: 'sleep', active: true });
    let status = await nativeInvoke('vault_status');
    assert.equal(status.session_active, false, 'resuming sleep must not clear an outstanding session lock');
    await nativeInvoke('e2e_os_event', { reason: 'session-lock', active: true });
    await browser.waitUntil(async () => (await nativeInvoke('vault_status')).session_active, {
      timeout: 15_000,
      timeoutMsg: 'The synthetic OS session unlock did not update native status.',
    });
    status = await nativeInvoke('vault_status');
    assert.equal(status.unlocked, false, 'OS resume must never unlock the vault');

    await $('input[type="password"]').setValue(passphrase);
    await $('button*=Unlock vault').click();
    await browser.waitUntil(async () => (await $('h1').getText()).includes('A little more clarity.'), {
      timeout: 60_000,
      timeoutMsg: 'Passphrase unlock did not restore the saved ledger after lifecycle lock.',
    });
    await $('button*=REWE').click();
    assert.equal(await $('.modal p').getText(), persistedNote, 'a stale save overwrote the last committed note');
    await $('button=Done').click();

    await $('button*=Settings').click();
    await $('button*=Lock vault').click();
    await browser.waitUntil(async () => (await $('h1').getText()).includes('Welcome back.'), {
      timeout: 30_000,
      timeoutMsg: 'The app did not lock after its reopened save.',
    });
    fs.writeFileSync(path.join(process.env.GELDAPP_E2E_DATA_DIR, 'vault.enc'), 'synthetic deliberate corruption');
  });
});
