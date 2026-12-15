export type SessionSnapshot = {
  generation: number;
  session_active: boolean;
  unlocked: boolean;
  lock_reason?: string | null;
};

export type VaultLockedEvent = {
  generation: number;
  reason: string;
};

export type VaultSessionActiveEvent = {
  generation: number;
  session_active: boolean;
};

export type SessionTicket = {
  generation: number;
  epoch: number;
};

export class LatestRequest {
  private sequence = 0;

  start(): number {
    this.sequence += 1;
    return this.sequence;
  }

  invalidate(): void {
    this.sequence += 1;
  }

  isCurrent(request: number): boolean {
    return request === this.sequence;
  }
}

export function suspendUnverified(verification: LatestRequest, status: LatestRequest, hide: () => void): void {
  verification.invalidate();
  status.invalidate();
  hide();
}

export function shouldSendActivityPing(isTrusted: boolean, now: number, lastPing: number, intervalMs = 10_000): boolean {
  return isTrusted && now - lastPing >= intervalMs;
}

export type SessionReconciliation = {
  accepted: boolean;
  generationChanged: boolean;
  becameLocked: boolean;
  becameUnlocked: boolean;
  invalidated: boolean;
  unlocked: boolean;
};

/** Frontend fence for operations that can finish after a native lock. */
export class SessionEpoch {
  private generation: number | null = null;
  private epoch = 0;
  private unlocked = false;

  reconcile(status: SessionSnapshot): SessionReconciliation {
    if (this.generation !== null && status.generation < this.generation) {
      return {
        accepted: false,
        generationChanged: false,
        becameLocked: false,
        becameUnlocked: false,
        invalidated: false,
        unlocked: this.unlocked,
      };
    }

    const generationChanged = this.generation !== status.generation;
    const wasUnlocked = this.unlocked;
    if (generationChanged) {
      this.generation = status.generation;
      this.epoch += 1;
    }

    const canUnlock = status.session_active && status.unlocked;
    if (!canUnlock && wasUnlocked && !generationChanged) this.epoch += 1;
    this.unlocked = canUnlock;

    return {
      accepted: true,
      generationChanged,
      becameLocked: wasUnlocked && !canUnlock,
      becameUnlocked: !wasUnlocked && canUnlock,
      invalidated: generationChanged || (wasUnlocked && !canUnlock),
      unlocked: canUnlock,
    };
  }

  lock(event: VaultLockedEvent): boolean {
    if (this.generation !== null && event.generation < this.generation) return false;
    // A delayed event for the lock that created this generation must not lock a
    // newer, successful unlock in the same native generation.
    if (event.generation === this.generation && this.unlocked) return false;
    if (event.generation === this.generation && !this.unlocked) return false;

    this.generation = event.generation;
    this.epoch += 1;
    this.unlocked = false;
    return true;
  }

  capture(): SessionTicket | null {
    return this.unlocked && this.generation !== null
      ? { generation: this.generation, epoch: this.epoch }
      : null;
  }

  captureUnlock(generation: number): SessionTicket | null {
    return generation === this.generation
      ? { generation, epoch: this.epoch }
      : null;
  }

  isCurrent(ticket: SessionTicket | null, requireUnlocked = true): boolean {
    return Boolean(
      ticket &&
        ticket.generation === this.generation &&
        ticket.epoch === this.epoch &&
        (!requireUnlocked || this.unlocked),
    );
  }

  isGenerationCurrent(generation: number): boolean {
    return generation === this.generation;
  }

  invalidatePendingUiWork(): void {
    this.epoch += 1;
  }
}

export async function verifySessionSnapshot(
  session: SessionEpoch,
  ticket: SessionTicket,
  readSnapshot: () => Promise<SessionSnapshot>,
  handlers: { active: () => boolean; unknown: () => void; locked: (snapshot: SessionSnapshot) => void; verified: () => void },
  timeoutMs = 5000,
): Promise<void> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const timeout = new Promise<null>(resolve => { timer = setTimeout(() => resolve(null), timeoutMs); });
  let snapshot: SessionSnapshot | null;
  try {
    snapshot = await Promise.race([Promise.resolve().then(readSnapshot).catch(() => null), timeout]);
  } finally {
    clearTimeout(timer);
  }
  if (!handlers.active() || !session.isCurrent(ticket)) return;
  if (!snapshot) {
    handlers.unknown();
    return;
  }
  const result = session.reconcile(snapshot);
  if (!result.accepted) return;
  if (result.invalidated || !snapshot.unlocked || !snapshot.session_active) handlers.locked(snapshot);
  else handlers.verified();
}

export async function lockAfterSaves(
  isCurrent: () => boolean,
  pendingSaves: Promise<unknown>,
  saveLatest: () => Promise<void>,
  lock: () => Promise<void>,
  onLocked: () => void,
): Promise<boolean> {
  if (!isCurrent()) return false;
  await pendingSaves;
  if (!isCurrent()) return false;
  await saveLatest();
  if (!isCurrent()) return false;
  await lock();
  onLocked();
  return true;
}

export async function applyIfCurrent<T>(
  operation: Promise<T>,
  isCurrent: () => boolean,
  apply: (value: T) => void,
): Promise<boolean> {
  const result = await operation;
  if (!isCurrent()) return false;
  apply(result);
  return true;
}
