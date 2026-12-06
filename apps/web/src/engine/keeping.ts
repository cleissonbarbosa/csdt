/**
 * Where the engine in the browser keeps its database: the image of a
 * FerrousDB file (`apps/server/src/store.rs`), held by the page in the
 * browser's IndexedDB. The engine holds the database in memory and never
 * reaches the browser's storage itself; this module hands it the image when
 * it starts and keeps the one it hands back after a change.
 *
 * One tab at a time keeps it. Each tab's engine holds a copy, and a copy
 * written back over another's would lose what the other kept, so the first
 * tab takes a lock for as long as it is open and a tab opened beside it
 * keeps nothing and says why.
 *
 * Storage and locks belong to an origin, which a static host may share
 * between sites (every project site of an account on GitHub Pages): the
 * database and the lock are named after the path the site is served from,
 * so two builds of AEGIS on one origin keep apart. Any page of the origin
 * can still read them, which `docs/SECURITY.md` says.
 */
import { t } from '@/i18n';

import type { Keeping } from './binding';

/** The image as the page keeps it. */
export interface Drawer {
  /** The image kept last, or null when nothing was kept yet. */
  read(): Promise<Uint8Array | null>;
  /** Keeps `image` in place of the one kept before. */
  write(image: Uint8Array): Promise<void>;
}

/** What the engine starts with, and where its changes go. */
export interface Kept {
  keeping: Keeping;
  /** Where to keep the image after a change; null when nothing is kept. */
  drawer: Drawer | null;
}

/** The part of the engine that hands its image back (`binding.ts`). */
export interface ImageSource {
  takeImage(nowMs: number): Uint8Array | null;
  loseDatabase(reason: string, nowMs: number): void;
}

/** Name of the lock the tab that keeps the database holds, for the site at `base`. */
export function lockName(base: string): string {
  return `aegis-database ${base}`;
}

/** Name of the IndexedDB database the image is kept in, for the site at `base`. */
export function databaseName(base: string): string {
  return `aegis ${base}`;
}

const STORE = 'engine';
const KEY = 'database';

function reasonOf(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}

/**
 * Takes the lock for as long as this worker lives, if no other tab holds
 * it. True when this tab holds it, or when the browser has no locks to take.
 */
export function holdLock(locks: LockManager | undefined, name: string): Promise<boolean> {
  if (!locks) return Promise.resolve(true);
  return new Promise((resolve, reject) => {
    locks
      .request(name, { ifAvailable: true }, (lock) => {
        resolve(lock !== null);
        // Held until the worker goes away.
        return lock === null ? undefined : new Promise<never>(() => undefined);
      })
      .catch(reject);
  });
}

/**
 * What the engine is to start with: the image the browser kept (none for a
 * new database), or the reason nothing can be kept in this tab.
 */
export async function openKept(
  locks: LockManager | undefined,
  lock: string,
  open: (() => Promise<Drawer>) | null,
): Promise<Kept> {
  const refused = (reason: string): Kept => ({
    keeping: { kind: 'refused', reason },
    drawer: null,
  });
  if (!open) {
    return refused(t('This browser gives the page no storage (IndexedDB), so nothing is kept.'));
  }
  try {
    if (!(await holdLock(locks, lock))) {
      return refused(
        t(
          'This site is open in another tab, which keeps the saved sessions and the last import. Close it and reload this page to keep them here.',
        ),
      );
    }
    const drawer = await open();
    const image = await drawer.read();
    return { keeping: { kind: 'image', image: image ?? new Uint8Array() }, drawer };
  } catch (cause) {
    return refused(
      t('This browser did not open its storage (IndexedDB), so nothing is kept: {reason}', {
        reason: reasonOf(cause),
      }),
    );
  }
}

/**
 * Keeps the image the engine hands back, if it changed. When the browser
 * does not keep it, the engine is told, and keeps nothing from then on.
 * Returns the drawer to keep the next change in, or null.
 */
export async function keepChanges(
  engine: ImageSource,
  drawer: Drawer | null,
  now: () => number,
): Promise<Drawer | null> {
  if (!drawer) return null;
  const image = engine.takeImage(now());
  if (!image) return drawer;
  try {
    await drawer.write(image);
    return drawer;
  } catch (cause) {
    engine.loseDatabase(
      t(
        'This browser did not keep the last change ({reason}), so nothing more is kept in this tab. Reload the page to see what it kept.',
        { reason: reasonOf(cause) },
      ),
      now(),
    );
    return null;
  }
}

function done<T>(request: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error ?? new Error('IndexedDB'));
  });
}

/** The image in the browser's IndexedDB: one value in a database of its own. */
export async function indexedDrawer(factory: IDBFactory, name: string): Promise<Drawer> {
  const opening = factory.open(name, 1);
  opening.onupgradeneeded = () => {
    opening.result.createObjectStore(STORE);
  };
  const database = await done(opening);
  return {
    async read() {
      const value: unknown = await done(
        database.transaction(STORE, 'readonly').objectStore(STORE).get(KEY),
      );
      if (value === undefined) return null;
      if (value instanceof Uint8Array) return value;
      if (value instanceof ArrayBuffer) return new Uint8Array(value);
      throw new Error(t('what is kept under the database is not an image'));
    },
    write(image) {
      return new Promise((resolve, reject) => {
        // Strict: kept on disk before the change is answered.
        const transaction = database.transaction(STORE, 'readwrite', { durability: 'strict' });
        transaction.objectStore(STORE).put(image, KEY);
        transaction.oncomplete = () => resolve();
        transaction.onerror = () => reject(transaction.error ?? new Error('IndexedDB'));
        transaction.onabort = () => reject(transaction.error ?? new Error('IndexedDB'));
      });
    },
  };
}
