import { describe, expect, it, vi } from 'vitest';
import { applyIfCurrent, LatestRequest, lockAfterSaves, SessionEpoch, shouldSendActivityPing, suspendUnverified, verifySessionSnapshot } from './session';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { VaultGate } from './Vault';
import type { VaultStatus } from './storage';

const unlocked = (generation: number) => ({ generation, session_active: true, unlocked: true });
const locked = (generation: number) => ({ generation, session_active: true, unlocked: false });

describe('SessionEpoch', () => {
  it('invalidates outstanding loads when a newer lock generation arrives', async () => {
    const session = new SessionEpoch();
    session.reconcile(unlocked(7));
    const ticket = session.capture();
    let resolveLoad!: (value: string) => void;
    const load = new Promise<string>((resolve) => { resolveLoad = resolve; });
    const apply = vi.fn();

    const completion = applyIfCurrent(load, () => session.isCurrent(ticket), apply);
    expect(session.lock({ generation: 8, reason: 'idle' })).toBe(true);
    resolveLoad('decrypted ledger');

    await expect(completion).resolves.toBe(false);
    expect(apply).not.toHaveBeenCalled();
  });

  it('rejects an unlock completion from before a session lock', () => {
    const session = new SessionEpoch();
    session.reconcile(locked(3));
    const attempt = session.captureUnlock(3);

    expect(session.lock({ generation: 4, reason: 'session-lock' })).toBe(true);
    expect(session.isCurrent(attempt, false)).toBe(false);
  });

  it('ignores stale status and delayed lock events from a prior unlock in the same generation', () => {
    const session = new SessionEpoch();
    session.reconcile(unlocked(9));

    expect(session.reconcile(locked(8)).accepted).toBe(false);
    expect(session.lock({ generation: 9, reason: 'idle' })).toBe(false);
    expect(session.capture()).not.toBeNull();
  });

  it('reconciles missed lock events on resume before allowing old work to apply', () => {
    const session = new SessionEpoch();
    session.reconcile(unlocked(10));
    const ticket = session.capture();

    const result = session.reconcile(locked(11));
    expect(result.accepted).toBe(true);
    expect(result.invalidated).toBe(true);
    expect(result.becameLocked).toBe(true);
    expect(session.isCurrent(ticket)).toBe(false);
  });

  it('detects a missed idle event from the native session snapshot and rejects stale work', async () => {
    const session = new SessionEpoch();
    session.reconcile(unlocked(12));
    const ticket = session.capture();
    const apply = vi.fn();

    // The idle event was lost; the periodic native snapshot observes the bumped epoch.
    const result = session.reconcile({ generation: 13, session_active: true, unlocked: false });
    expect(result.invalidated).toBe(true);
    await expect(applyIfCurrent(Promise.resolve('old decrypted data'), () => session.isCurrent(ticket), apply)).resolves.toBe(false);
    expect(apply).not.toHaveBeenCalled();
  });
});

describe('session verification with pending edits', () => {
  it.each(['rejected','delayed'])('hides on a %s snapshot without cancelling a pending save, then restores the edits', async failure => {
    vi.useFakeTimers();
    try {
      const session = new SessionEpoch();
      session.reconcile(unlocked(7));
      const ticket = session.capture()!;
      let visible = true;
      let ledger: string | null = 'edited ledger';
      let saved = '';
      let finishSave!: () => void;
      const pendingSave = new Promise<void>(resolve => { finishSave = resolve; }).then(() => {
        if (session.isCurrent(ticket)) saved = ledger!;
      });
      let finishSnapshot!: (value: ReturnType<typeof unlocked>) => void;
      const delayed = new Promise<ReturnType<typeof unlocked>>(resolve => { finishSnapshot = resolve; });
      const handlers = {active:()=>true, unknown:()=>{visible=false;}, locked:()=>{visible=false;ledger=null;}, verified:()=>{visible=true;}};
      const check = verifySessionSnapshot(session,ticket,()=>failure==='rejected'?Promise.reject(new Error('unavailable')):delayed,handlers,50);
      if (failure==='delayed') await vi.advanceTimersByTimeAsync(50);
      await check;
      expect(visible).toBe(false);
      expect(ledger).toBe('edited ledger');
      finishSave();
      await pendingSave;
      expect(saved).toBe('edited ledger');
      await verifySessionSnapshot(session,ticket,async()=>unlocked(7),handlers);
      expect(visible).toBe(true);
      expect(ledger).toBe('edited ledger');
      finishSnapshot(locked(8));
      await Promise.resolve();
      expect(ledger).toBe('edited ledger');
    } finally { vi.useRealTimers(); }
  });

  it('discards pending data and fences the save only after a confirmed lock', async () => {
    const session = new SessionEpoch();
    session.reconcile(unlocked(7));
    const ticket = session.capture()!;
    let visible = true;
    let ledger: string | null = 'unsaved edit';
    let warned = false;
    let finishSave!: () => void;
    let saved = false;
    const pendingSave = new Promise<void>(resolve => { finishSave = resolve; }).then(() => {
      if (session.isCurrent(ticket)) saved = true;
    });
    await verifySessionSnapshot(session,ticket,async()=>locked(8),{
      active:()=>true,
      unknown:()=>{visible=false;},
      locked:()=>{visible=false;warned=ledger!==null;ledger=null;},
      verified:()=>{visible=true;},
    });
    finishSave();
    await pendingSave;
    expect({visible,ledger,warned,saved}).toEqual({visible:false,ledger:null,warned:true,saved:false});
  });

  it('ignores a snapshot that returns after the workspace was hidden', async () => {
    const session = new SessionEpoch();
    session.reconcile(unlocked(7));
    const ticket = session.capture()!;
    let active = true;
    let finish!: (value: ReturnType<typeof unlocked>) => void;
    const pending = new Promise<ReturnType<typeof unlocked>>(resolve => { finish = resolve; });
    const verified = vi.fn();
    const check = verifySessionSnapshot(session,ticket,()=>pending,{active:()=>active,unknown:vi.fn(),locked:vi.fn(),verified});
    active = false;
    finish(unlocked(7));
    await check;
    expect(verified).not.toHaveBeenCalled();
    expect(session.isCurrent(ticket)).toBe(true);
  });

  it('keeps edits hidden when a pre-lock snapshot returns after lock and refresh fail', async () => {
    const session = new SessionEpoch();
    session.reconcile(unlocked(7));
    const ticket = session.capture()!;
    const verification = new LatestRequest();
    const status = new LatestRequest();
    let visible = true;
    const ledger = 'pending edit';
    let saved = '';
    let finishSave!: () => void;
    const save = new Promise<void>(resolve => { finishSave=resolve; }).then(()=>{if(session.isCurrent(ticket))saved=ledger;});
    let finishSnapshot!: (value: ReturnType<typeof unlocked>) => void;
    const pending = new Promise<ReturnType<typeof unlocked>>(resolve => { finishSnapshot=resolve; });
    const preLock = verification.start();
    const handlers = {active:()=>verification.isCurrent(preLock),unknown:vi.fn(),locked:vi.fn(),verified:()=>{visible=true;}};
    const stale = verifySessionSnapshot(session,ticket,()=>pending,handlers);
    const lock = vi.fn().mockRejectedValue(new Error('lock response lost'));
    const refresh = vi.fn().mockRejectedValue(new Error('status unavailable'));
    try { await lock(); } catch {
      suspendUnverified(verification,status,()=>{visible=false;});
      try { await refresh(); } catch { suspendUnverified(verification,status,()=>{visible=false;}); }
    }
    finishSnapshot(unlocked(7));
    await stale;
    expect(visible).toBe(false);
    finishSave();
    await save;
    expect(saved).toBe(ledger);
    const fresh = verification.start();
    await verifySessionSnapshot(session,ticket,async()=>unlocked(7),{...handlers,active:()=>verification.isCurrent(fresh)});
    expect(visible).toBe(true);
    expect(saved).toBe(ledger);
  });

  it('warns at the lock screen if the last changes were not confirmed saved', () => {
    const status: VaultStatus = {vault_exists:true,unlocked:false,generation:8,session_active:true,lock_reason:null,legacy_files:[],biometric_enabled:false,biometric_available:false,biometric_supported:false,biometric_signing_entitlements:null,previous_vault_exists:false};
    const render=(unsavedChangesLost:boolean)=>renderToStaticMarkup(createElement(VaultGate,{status,unsavedChangesLost,onUnlocked:async()=>{},isGenerationCurrent:()=>true,reconcileStatus:async()=>{}}));
    expect(render(true)).toContain('The vault locked before all changes could be confirmed saved.');
    expect(render(false)).not.toContain('The vault locked before all changes could be confirmed saved.');
  });
});

describe('LatestRequest', () => {
  it('rejects an older same-generation status response after a newer request starts', () => {
    const requests = new LatestRequest();
    const focusRefresh = requests.start();
    const sessionActiveRefresh = requests.start();

    expect(requests.isCurrent(focusRefresh)).toBe(false);
    expect(requests.isCurrent(sessionActiveRefresh)).toBe(true);
    requests.invalidate();
    expect(requests.isCurrent(sessionActiveRefresh)).toBe(false);
  });
});

describe('activity signal', () => {
  it('ignores synthetic events and throttles trusted input', () => {
    expect(shouldSendActivityPing(false, 20_000, 0)).toBe(false);
    expect(shouldSendActivityPing(true, 5_000, 0)).toBe(false);
    expect(shouldSendActivityPing(true, 10_000, 0)).toBe(true);
    expect(shouldSendActivityPing(true, 19_999, 10_000)).toBe(false);
    expect(shouldSendActivityPing(true, 20_000, 10_000)).toBe(true);
  });
});

describe('lockAfterSaves', () => {
  it('drains queued writes, saves the latest snapshot, then locks', async () => {
    const events: string[] = [];
    const result = await lockAfterSaves(
      () => true,
      Promise.resolve().then(() => events.push('drained')),
      async () => { events.push('saved'); },
      async () => { events.push('locked'); },
      () => { events.push('cleared'); },
    );

    expect(result).toBe(true);
    expect(events).toEqual(['drained', 'saved', 'locked', 'cleared']);
  });

  it('clears the workspace after successful manual lock even when the lock event was lost', async () => {
    const session = new SessionEpoch();
    session.reconcile(unlocked(21));
    const ticket = session.capture();
    const events: string[] = [];

    const completed = await lockAfterSaves(
      () => session.isCurrent(ticket),
      Promise.resolve(),
      async () => { events.push('saved'); },
      async () => { events.push('native-locked-event-not-delivered'); },
      () => {
        expect(session.lock({ generation: 22, reason: 'manual' })).toBe(true);
        events.push('workspace-cleared');
      },
    );

    expect(completed).toBe(true);
    expect(events).toEqual(['saved', 'native-locked-event-not-delivered', 'workspace-cleared']);
    expect(session.isCurrent(ticket)).toBe(false);
    expect(session.lock({ generation: 22, reason: 'manual' })).toBe(false);
  });

  it('does not save or call native lock if a forced lock invalidates the pending drain', async () => {
    const events: string[] = [];
    let current = true;
    let resolveDrain!: () => void;
    const drain = new Promise<void>((resolve) => { resolveDrain = resolve; });
    const save = vi.fn(async () => { events.push('saved'); });
    const lock = vi.fn(async () => { events.push('locked'); });
    const operation = lockAfterSaves(() => current, drain, save, lock, () => events.push('cleared'));

    current = false;
    events.push('native-auto-lock-cleared');
    resolveDrain();

    await expect(operation).resolves.toBe(false);
    expect(events).toEqual(['native-auto-lock-cleared']);
    expect(save).not.toHaveBeenCalled();
    expect(lock).not.toHaveBeenCalled();
  });

  it('keeps the workspace open when a user-requested final save fails', async () => {
    const clear = vi.fn();
    const lock = vi.fn();
    await expect(lockAfterSaves(
      () => true,
      Promise.resolve(),
      async () => { throw new Error('disk full'); },
      lock,
      clear,
    )).rejects.toThrow('disk full');
    expect(lock).not.toHaveBeenCalled();
    expect(clear).not.toHaveBeenCalled();
  });
});
