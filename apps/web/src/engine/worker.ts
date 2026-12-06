/**
 * The worker that holds the in-browser engine: it loads the module, starts
 * the simulation with the database the browser kept (`keeping.ts`), lets
 * wall-clock time pass, answers the page and keeps what the engine hands
 * back after a change. Nothing in it knows what a request means; that is the
 * module's business.
 */
import { t } from '@/i18n';

import wasmUrl from './aegis.wasm?url';
import { Engine, EngineError } from './binding';
import {
  databaseName,
  type Drawer,
  indexedDrawer,
  keepChanges,
  lockName,
  openKept,
} from './keeping';
import { DEFAULT_SEED, type FromWorker, type ToWorker } from './messages';

interface Scope {
  postMessage(message: FromWorker): void;
  onmessage: ((event: MessageEvent<ToWorker>) => void) | null;
}

const scope = self as unknown as Scope;
/** Wall-clock time in milliseconds since 1970, and never going back. */
const now = () => performance.timeOrigin + performance.now();

async function instantiate(): Promise<WebAssembly.Instance> {
  try {
    // The module imports nothing, so there is nothing to give it.
    return (await WebAssembly.instantiateStreaming(fetch(wasmUrl), {})).instance;
  } catch (cause) {
    if (cause instanceof WebAssembly.CompileError || cause instanceof WebAssembly.LinkError) {
      throw cause;
    }
  }
  // A host that does not serve the file as application/wasm: take the bytes.
  const response = await fetch(wasmUrl);
  if (!response.ok) {
    throw new Error(t('the engine module answered {status}', { status: response.status }));
  }
  return (await WebAssembly.instantiate(await response.arrayBuffer(), {})).instance;
}

interface Loaded {
  engine: Engine;
  /** Where the engine's changes are kept; null when nothing is kept. */
  drawer: Drawer | null;
}

async function load(): Promise<Loaded> {
  const factory = typeof indexedDB === 'undefined' ? null : indexedDB;
  // The path the site is served from: one origin may hold more than one.
  const base = import.meta.env.BASE_URL;
  const [instance, kept] = await Promise.all([
    instantiate(),
    openKept(
      typeof navigator === 'undefined' ? undefined : navigator.locks,
      lockName(base),
      factory && (() => indexedDrawer(factory, databaseName(base))),
    ),
  ]);
  const engine = Engine.from(instance.exports);
  engine.boot(DEFAULT_SEED, now(), kept.keeping);
  return { engine, drawer: kept.drawer };
}

function fail(cause: unknown): void {
  const reason = cause instanceof Error ? cause.message : String(cause);
  scope.postMessage({
    type: 'failed',
    message:
      cause instanceof EngineError
        ? reason
        : t('The simulation engine could not be loaded: {reason}', { reason }),
  });
}

const starting = load();
/** Whether somebody is listening to the stream. */
let subscribed = false;
let stopped = false;
/**
 * Whether a request is waiting for its change to be kept. Time does not pass
 * meanwhile, so nothing reaches the stream between a request and what it
 * told the stream; the next step makes up for it.
 */
let keeping = false;

function publish(messages: string[]): void {
  if (subscribed && messages.length > 0) scope.postMessage({ type: 'stream', messages });
}

async function handle(loaded: Loaded, message: ToWorker): Promise<void> {
  const { engine } = loaded;
  switch (message.type) {
    case 'request': {
      const answer = engine.request(message.method, message.path, message.body, now());
      // A change is kept before it is answered, so what was said to be
      // saved is there when the page is loaded again.
      keeping = true;
      try {
        loaded.drawer = await keepChanges(engine, loaded.drawer, now);
      } finally {
        keeping = false;
      }
      scope.postMessage({
        type: 'response',
        id: message.id,
        status: answer.status,
        body: answer.body,
      });
      publish(answer.stream);
      break;
    }
    case 'open':
      subscribed = true;
      publish(engine.open(now()));
      break;
    case 'message':
      publish(engine.message(message.text, now()));
      break;
    case 'close':
      subscribed = false;
      break;
  }
}

async function guarded(work: () => void | Promise<void>): Promise<void> {
  if (stopped) return;
  try {
    await work();
  } catch (cause) {
    stopped = true;
    fail(cause);
  }
}

starting.then(
  ({ engine }) => {
    scope.postMessage({ type: 'ready' });
    let last = now();
    setInterval(() => {
      if (keeping) return;
      void guarded(() => {
        const at = now();
        publish(engine.advance(at - last, at));
        last = at;
      });
    }, engine.periodMs);
  },
  (cause: unknown) => {
    stopped = true;
    fail(cause);
  },
);

// Messages wait for the module to load, and for the one before them to be
// answered (and its change kept), in order.
let queue: Promise<void> = Promise.resolve();
scope.onmessage = (event) => {
  queue = queue.then(() =>
    starting.then(
      (loaded) => guarded(() => handle(loaded, event.data)),
      () => undefined,
    ),
  );
};
