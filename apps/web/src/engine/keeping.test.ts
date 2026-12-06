/**
 * How the page keeps the engine's database: one tab at a time, the image
 * read once when the engine starts and written after each change, and a
 * browser that refuses it reported to the engine rather than hidden. The
 * real IndexedDB is exercised by the static site's end-to-end tests.
 */
import { describe, expect, it, vi } from 'vitest';

import { type Drawer, holdLock, keepChanges, lockName, openKept } from './keeping';

const LOCK = lockName('/aegis/');

/** A lock manager whose lock is held by another tab, or free. */
function locks(free: boolean) {
  const request = vi.fn(
    (
      _name: string,
      _options: LockOptions,
      callback: (lock: Lock | null) => Promise<unknown> | unknown,
    ) => {
      const held = callback(free ? ({ name: LOCK, mode: 'exclusive' } as Lock) : null);
      return Promise.resolve(held);
    },
  );
  return { request, manager: { request } as unknown as LockManager };
}

function drawer(kept: Uint8Array | null = null): Drawer & {
  write: ReturnType<typeof vi.fn<(image: Uint8Array) => Promise<void>>>;
} {
  return {
    read: () => Promise.resolve(kept),
    write: vi.fn<(image: Uint8Array) => Promise<void>>(() => Promise.resolve()),
  };
}

describe('the names', () => {
  it('follow the path the site is served from', () => {
    expect(lockName('/aegis/')).not.toBe(lockName('/'));
  });
});

describe('the lock', () => {
  it('is asked for without waiting, and held by the first tab', async () => {
    const free = locks(true);
    await expect(holdLock(free.manager, LOCK)).resolves.toBe(true);
    expect(free.request).toHaveBeenCalledWith(LOCK, { ifAvailable: true }, expect.any(Function));
    // The callback's promise is what holds the lock: it never settles.
    const held = free.request.mock.results[0]!.value as Promise<unknown>;
    const settled = await Promise.race([held.then(() => 'settled'), Promise.resolve('pending')]);
    expect(settled).toBe('pending');
  });

  it('is not had when another tab holds it', async () => {
    await expect(holdLock(locks(false).manager, LOCK)).resolves.toBe(false);
  });

  it('is not needed where the browser has no locks', async () => {
    await expect(holdLock(undefined, LOCK)).resolves.toBe(true);
  });
});

describe('what the engine starts with', () => {
  it('is the image the browser kept', async () => {
    const image = new Uint8Array([1, 2, 3]);
    const kept = drawer(image);
    const opened = await openKept(locks(true).manager, LOCK, () => Promise.resolve(kept));
    expect(opened.keeping).toEqual({ kind: 'image', image });
    expect(opened.drawer).toBe(kept);
  });

  it('is a new database when nothing was kept yet', async () => {
    const opened = await openKept(locks(true).manager, LOCK, () => Promise.resolve(drawer()));
    expect(opened.keeping).toEqual({ kind: 'image', image: new Uint8Array() });
  });

  it('is nothing, and why, when another tab keeps it', async () => {
    const open = vi.fn(() => Promise.resolve(drawer()));
    const opened = await openKept(locks(false).manager, LOCK, open);
    expect(open).not.toHaveBeenCalled();
    expect(opened.drawer).toBeNull();
    expect(opened.keeping).toEqual({
      kind: 'refused',
      reason: expect.stringContaining('open in another tab') as string,
    });
  });

  it('is nothing, and why, without storage or when it does not open', async () => {
    const none = await openKept(undefined, LOCK, null);
    expect(none.keeping).toEqual({
      kind: 'refused',
      reason: expect.stringContaining('no storage (IndexedDB)') as string,
    });
    const failed = await openKept(undefined, LOCK, () =>
      Promise.reject(new Error('the database is blocked')),
    );
    expect(failed.drawer).toBeNull();
    expect(failed.keeping).toEqual({
      kind: 'refused',
      reason: expect.stringContaining('the database is blocked') as string,
    });
  });
});

describe('a change', () => {
  const now = () => 1_700_000_000_000;

  function engine(image: Uint8Array | null) {
    return { takeImage: vi.fn(() => image), loseDatabase: vi.fn() };
  }

  it('is kept when the engine hands an image back, and only then', async () => {
    const kept = drawer();
    await expect(keepChanges(engine(null), kept, now)).resolves.toBe(kept);
    expect(kept.write).not.toHaveBeenCalled();

    const image = new Uint8Array([9, 9]);
    await expect(keepChanges(engine(image), kept, now)).resolves.toBe(kept);
    expect(kept.write).toHaveBeenCalledWith(image);
  });

  it('is not asked for when nothing is kept', async () => {
    const nothing = engine(new Uint8Array([1]));
    await expect(keepChanges(nothing, null, now)).resolves.toBeNull();
    expect(nothing.takeImage).not.toHaveBeenCalled();
  });

  it('the browser refused is told to the engine, and nothing more is kept', async () => {
    const full = drawer();
    full.write.mockRejectedValue(new Error('QuotaExceededError'));
    const refused = engine(new Uint8Array([1]));
    await expect(keepChanges(refused, full, now)).resolves.toBeNull();
    expect(refused.loseDatabase).toHaveBeenCalledWith(
      expect.stringContaining('QuotaExceededError'),
      now(),
    );
  });
});
