/**
 * Saving a session, sharing it, and opening one.
 *
 * A session is what reproduces the experiment on screen: the seed and the
 * commands of the timeline, where the cursor is, how the model is being
 * looked at, and the platform's files when they are not the bundled ones.
 * It can be saved as a file or, when small enough, carried by a link; a
 * server with a database (`AEGIS_DATABASE`), or the engine in the browser
 * with the database the page keeps, also keeps it by name. Opening
 * one replaces the timeline in use, so it is always shown first and opened
 * only when asked.
 */
import type { SavedSession } from '@aegis/contracts';
import { useQuery } from '@tanstack/react-query';
import { Download, FileUp, Link2, Save as SaveIcon, Trash2 } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';

import { KEPT } from '@/app/host';
import { queryClient, queryKeys } from '@/app/queryClient';
import {
  composeSession,
  currentView,
  describeSession,
  openSession,
  parseSession,
  sessionFromHash,
  sessionLink,
  type Parsed,
  type SessionFile,
} from '@/app/session';
import { Button, IconButton } from '@/components/ui/Button';
import { Dialog } from '@/components/ui/Dialog';
import { utcMoment } from '@/features/capture/present';
import { downloadJson } from '@/features/workspace/files';
import { t } from '@/i18n';
import { formatClock } from '@/lib/format';
import { api, ApiError } from '@/providers/api';
import { useNotices } from '@/stores/notices';
import { useUi } from '@/stores/ui';

/** The arrangement a view names, as it is said. */
const ARRANGED: Record<NonNullable<NonNullable<SessionFile['view']>['arrangement']>, string> = {
  layers: t('arranged by layers'),
  regions: t('arranged by regions'),
  dependencies: t('arranged by dependencies'),
};

/** `node:use-auth` as the view names it: "with node use-auth selected". */
function selected(select: string): string {
  const at = select.indexOf(':');
  const kind = select.slice(0, at);
  const id = select.slice(at + 1);
  if (at >= 0 && kind === 'node') return t('with node {id} selected', { id });
  if (at >= 0 && kind === 'edge') return t('with edge {id} selected', { id });
  if (at >= 0 && kind === 'group') return t('with group {id} selected', { id });
  return t('with {selection} selected', { selection: select.replace(':', ' ') });
}

function Problem({ children }: { children: string }) {
  return (
    <p
      role="alert"
      className="mt-2 rounded-control border border-critical/40 bg-critical/10 px-2 py-1.5 text-[11px] leading-relaxed text-critical"
      data-testid="session-problem"
    >
      {children}
    </p>
  );
}

/** What a session holds, to check before saving it or opening it. */
function Contents({ session }: { session: SessionFile }) {
  const { data: scenarios } = useQuery({ queryKey: queryKeys.scenarios, queryFn: api.scenarios });
  const { recording } = session;
  return (
    <dl
      className="mt-2 grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-[11px]"
      data-testid="session-contents"
    >
      <dt className="text-ink-faint">{t('Platform')}</dt>
      <dd className="text-ink">
        <span className="code">{recording.topologyId}</span>
        {session.workspace
          ? t(
              session.workspace.files.length === 1 ? ', with its {n} file' : ', with its {n} files',
              {
                n: session.workspace.files.length,
              },
            )
          : t(', as bundled with AEGIS')}
      </dd>
      <dt className="text-ink-faint">{t('Seed')}</dt>
      <dd className="numeric text-ink">{recording.seed}</dd>
      <dt className="text-ink-faint">{t('Length')}</dt>
      <dd className="numeric text-ink">
        {formatClock(recording.durationMs)}
        {session.cursorMs !== undefined && (
          <span className="font-normal text-ink-dim">
            {t(', opened paused at {time}', { time: formatClock(session.cursorMs) })}
          </span>
        )}
      </dd>
      <dt className="text-ink-faint">{t('Commands')}</dt>
      <dd className="min-w-0 text-ink">
        <ul className="space-y-0.5">
          {describeSession(recording, scenarios?.scenarios).map((line, index) => (
            // The same command can be issued twice in one second.
            <li key={`${index}:${line}`} className="numeric">
              {line}
            </li>
          ))}
        </ul>
      </dd>
      {session.view && (
        <>
          <dt className="text-ink-faint">{t('View')}</dt>
          <dd className="text-ink">
            {[
              session.view.arrangement && ARRANGED[session.view.arrangement],
              session.view.view === 'table' && t('as a table'),
              session.view.select && selected(session.view.select),
            ]
              .filter(Boolean)
              .join(', ') || t('the overview')}
          </dd>
        </>
      )}
    </dl>
  );
}

/**
 * The sessions a server with a database keeps by name. Asked again each time
 * it is shown: another person connected may have saved or deleted one.
 */
function useSaved() {
  return useQuery({
    queryKey: queryKeys.savedSessions,
    queryFn: api.savedSessions,
    staleTime: 0,
  });
}

function Save() {
  const { data: kept } = useSaved();
  const [name, setName] = useState('');
  const { data: exported, error } = useQuery({
    queryKey: ['session'],
    queryFn: api.session,
    // The timeline moves on while the dialog is open; what is shown follows it.
    staleTime: 0,
    gcTime: 0,
    refetchInterval: 2000,
  });
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);

  /** The session as it is at the moment of asking, not as it was last shown. */
  const compose = async (): Promise<SessionFile | null> => {
    try {
      const fresh = await api.session();
      const workspace =
        fresh.workspaceOrigin === 'bundled' ? undefined : await api.exportWorkspace();
      return composeSession(fresh, currentView(), workspace);
    } catch (cause) {
      setFailure(cause instanceof ApiError ? cause.message : t('The session could not be read.'));
      return null;
    }
  };
  const save = async () => {
    setBusy(true);
    setFailure(null);
    const session = await compose();
    if (session) downloadJson(session, 'aegis-session.json');
    setBusy(false);
  };
  const keep = async () => {
    setBusy(true);
    setFailure(null);
    const session = await compose();
    if (session) {
      try {
        const saved = await api.saveSession(name, session);
        setName('');
        void queryClient.invalidateQueries({ queryKey: queryKeys.savedSessions });
        useNotices.getState().push('info', KEPT.notice(saved.name));
      } catch (cause) {
        setFailure(cause instanceof ApiError ? cause.message : KEPT.failed);
      }
    }
    setBusy(false);
  };
  const copy = async () => {
    setBusy(true);
    setFailure(null);
    const session = await compose();
    if (session) {
      const link = sessionLink(session, window.location.href);
      if (typeof link !== 'string') setFailure(link.reason);
      else {
        try {
          await navigator.clipboard.writeText(link);
          useNotices.getState().push('info', t('Link to this session copied.'));
        } catch {
          setFailure(t('The link could not be copied to the clipboard.'));
        }
      }
    }
    setBusy(false);
  };

  if (error) {
    return (
      <Problem>
        {error instanceof ApiError ? error.message : t('The session could not be read.')}
      </Problem>
    );
  }
  if (!exported) return <p className="mt-2 text-xs text-ink-faint">{t('Reading the timeline…')}</p>;
  const { decisions } = exported.omitted;
  return (
    <div data-testid="session-save" data-reproducible={exported.reproducible}>
      <Contents session={composeSession(exported, currentView())} />
      {exported.workspaceOrigin !== 'bundled' && (
        <p className="mt-2 text-[11px] leading-relaxed text-ink-dim">
          {t(
            'This platform is not the bundled one, so the file carries its files too. A link cannot.',
          )}
        </p>
      )}
      {decisions > 0 && (
        <p className="mt-2 text-[11px] leading-relaxed text-ink-dim" data-testid="session-omitted">
          {t('This session omits {items}.', {
            items: t(
              decisions === 1
                ? '{n} authorization decision evaluated by hand'
                : '{n} authorization decisions evaluated by hand',
              { n: decisions },
            ),
          })}
        </p>
      )}
      {!exported.reproducible && (
        <Problem>
          {t('This timeline cannot be reproduced from a session: {reason}.', {
            // The server's note is shown as the server wrote it.
            reason: exported.note ?? t('part of it is missing'),
          })}
        </Problem>
      )}
      {failure && <Problem>{failure}</Problem>}
      <div className="mt-3 flex flex-wrap items-center gap-2">
        <Button
          size="sm"
          variant="primary"
          icon={<Download size={12} aria-hidden />}
          disabled={busy || !exported.reproducible}
          onClick={() => void save()}
          data-testid="session-download"
        >
          {t('Save as a file')}
        </Button>
        <Button
          size="sm"
          icon={<Link2 size={12} aria-hidden />}
          disabled={busy || !exported.reproducible || exported.workspaceOrigin !== 'bundled'}
          onClick={() => void copy()}
          data-testid="session-copy-link"
          title={t(
            'The session travels in the part of the address after #, which is not sent to any server',
          )}
        >
          {t('Copy a link')}
        </Button>
      </div>
      {kept?.enabled && (
        <form
          className="mt-3"
          data-testid="session-keep"
          onSubmit={(event) => {
            event.preventDefault();
            void keep();
          }}
        >
          <div className="flex flex-wrap items-center gap-2">
            <input
              type="text"
              value={name}
              maxLength={120}
              onChange={(event) => setName(event.target.value)}
              placeholder={t('Name, such as the incident it reproduces')}
              aria-label={KEPT.nameLabel}
              data-testid="session-keep-name"
              className="h-7 min-w-0 flex-1 rounded-control border border-line-strong bg-paper px-2 text-[11px] text-ink placeholder:text-ink-faint"
            />
            <Button
              type="submit"
              size="sm"
              icon={<SaveIcon size={12} aria-hidden />}
              disabled={busy || !exported.reproducible || name.trim() === ''}
              data-testid="session-keep-save"
            >
              {KEPT.save}
            </Button>
          </div>
          <p className="caption mt-1">{KEPT.where}</p>
        </form>
      )}
      {!kept?.enabled && kept?.problem && (
        // Why nothing is kept here although this host keeps things: as the
        // engine or the server wrote it.
        <p className="caption mt-3" data-testid="session-keep-problem">
          {t('Sessions are not kept: {problem}', { problem: kept.problem })}
        </p>
      )}
    </div>
  );
}

/** One saved session in a line: its name, platform, length and when it was saved. */
function SavedLine({ session }: { session: SavedSession }) {
  return (
    <div className="min-w-0 flex-1">
      <p className="truncate text-ink" title={session.name}>
        {session.name}
      </p>
      <p className="numeric truncate text-ink-faint">
        <span className="code">{session.topologyId}</span>
        {' · '}
        {formatClock(session.durationMs)}
        {' · '}
        <time dateTime={new Date(session.savedAtMs).toISOString()}>
          {t('{time} UTC', { time: utcMoment(session.savedAtMs) })}
        </time>
        {session.carriesPlatform && ` · ${t('with its platform files')}`}
      </p>
    </div>
  );
}

/**
 * What is kept, to look at and then open as a file is opened. Nothing at
 * all is shown without a database, or with nothing saved yet.
 */
function Saved({ onPick }: { onPick: (picked: Parsed) => void }) {
  const { data: kept } = useSaved();
  const [confirming, setConfirming] = useState<number | null>(null);
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  if (!kept?.enabled || kept.sessions.length === 0) return null;

  const pick = async (id: number) => {
    setBusy(true);
    setFailure(null);
    try {
      onPick({ session: await api.savedSession(id) });
    } catch (cause) {
      setFailure(
        cause instanceof ApiError ? cause.message : t('The saved session could not be read.'),
      );
    }
    setBusy(false);
  };
  const remove = async (id: number) => {
    setBusy(true);
    setFailure(null);
    try {
      queryClient.setQueryData(queryKeys.savedSessions, await api.deleteSavedSession(id));
      setConfirming(null);
    } catch (cause) {
      setFailure(
        cause instanceof ApiError ? cause.message : t('The saved session could not be deleted.'),
      );
    }
    setBusy(false);
  };

  return (
    <div className="mt-3" data-testid="session-saved">
      <p className="text-[11px] text-ink-faint">{KEPT.saved}</p>
      <ul className="mt-1 divide-y divide-line rounded-control border border-line">
        {kept.sessions.map((session) => (
          <li
            key={session.id}
            className="flex items-center gap-2 px-2.5 py-1.5 text-[11px]"
            data-testid="session-saved-item"
          >
            <SavedLine session={session} />
            {confirming === session.id ? (
              <>
                <Button
                  size="sm"
                  variant="danger"
                  disabled={busy}
                  onClick={() => void remove(session.id)}
                  data-testid="session-saved-delete-confirm"
                >
                  {t('Delete for good')}
                </Button>
                <Button size="sm" disabled={busy} onClick={() => setConfirming(null)}>
                  {t('Keep it')}
                </Button>
              </>
            ) : (
              <>
                <Button
                  size="sm"
                  disabled={busy}
                  onClick={() => void pick(session.id)}
                  data-testid="session-saved-pick"
                >
                  {t('Look at it')}
                </Button>
                <IconButton
                  size="sm"
                  label={t('Delete “{name}”', { name: session.name })}
                  disabled={busy}
                  onClick={() => setConfirming(session.id)}
                  data-testid="session-saved-delete"
                >
                  <Trash2 size={12} aria-hidden />
                </IconButton>
              </>
            )}
          </li>
        ))}
      </ul>
      {failure && <Problem>{failure}</Problem>}
    </div>
  );
}

function Open({
  offered,
  onDone,
  onDecline,
}: {
  offered: Parsed | null;
  onDone: () => void;
  /** The session on offer was turned down. */
  onDecline: () => void;
}) {
  const [picked, setPicked] = useState<Parsed | null>(offered);
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => setPicked(offered), [offered]);

  const open = async (session: SessionFile) => {
    setBusy(true);
    setFailure(null);
    const problem = await openSession(session);
    setBusy(false);
    if (problem) {
      setFailure(problem);
      return;
    }
    useNotices.getState().push('info', t('Session opened: its timeline was simulated again.'));
    onDone();
  };

  return (
    <div data-testid="session-open">
      <div className="mt-2 flex flex-wrap items-center gap-2">
        <Button
          size="sm"
          icon={<FileUp size={12} aria-hidden />}
          onClick={() => input.current?.click()}
        >
          {t('Choose a session file')}
        </Button>
        <input
          ref={input}
          type="file"
          hidden
          accept=".json,application/json"
          aria-label={t('Session file to open')}
          data-testid="session-file"
          onChange={(event) => {
            const file = event.target.files?.[0];
            event.target.value = '';
            if (!file) return;
            setFailure(null);
            void file.text().then(
              (text) => setPicked(parseSession(text)),
              () => setPicked({ problem: t('The file could not be read.') }),
            );
          }}
        />
      </div>
      <Saved
        onPick={(chosen) => {
          setFailure(null);
          setPicked(chosen);
        }}
      />
      {picked && 'problem' in picked && <Problem>{picked.problem}</Problem>}
      {picked && 'session' in picked && (
        <div className="mt-3 rounded-control border border-line px-2.5 py-2">
          <p className="text-xs text-ink">{t('This session holds:')}</p>
          <Contents session={picked.session} />
          {failure && <Problem>{failure}</Problem>}
          <div className="mt-3 flex flex-wrap items-center gap-2">
            <Button
              size="sm"
              variant="primary"
              disabled={busy}
              onClick={() => void open(picked.session)}
              data-testid="session-open-confirm"
            >
              {busy ? t('Simulating it again…') : t('Open this session')}
            </Button>
            <Button
              size="sm"
              disabled={busy}
              onClick={() => {
                setPicked(null);
                onDecline();
              }}
            >
              {t('Not now')}
            </Button>
            <span className="caption">
              {picked.session.workspace
                ? t(
                    'Opening replaces the timeline in use and the platform files for everyone connected.',
                  )
                : t('Opening replaces the timeline in use for everyone connected.')}
            </span>
          </div>
        </div>
      )}
    </div>
  );
}

export function SessionDialog() {
  const open = useUi((state) => state.openPanel === 'session');
  // A link that carries a session is shown, never opened by itself: the
  // person who followed it decides whether to replace what is running.
  const [offered, setOffered] = useState<Parsed | null>(() =>
    typeof window === 'undefined' ? null : sessionFromHash(window.location.hash),
  );
  useEffect(() => {
    if (offered) useUi.getState().setPanel('session');
    // Only on arrival.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const forget = () => {
    if (!offered) return;
    setOffered(null);
    // The link has been dealt with; a reload should not offer it again.
    window.history.replaceState(
      window.history.state,
      '',
      `${window.location.pathname}${window.location.search}`,
    );
  };
  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) forget();
        useUi.getState().setPanel(next ? 'session' : null);
      }}
      title={t('Session')}
      description={t(
        'What reproduces the experiment on screen: the platform, the seed, the commands issued, the moment and the view. Opening a session simulates it again; no figure travels with it.',
      )}
    >
      {offered && (
        <p className="mb-3 text-xs leading-relaxed text-ink" data-testid="session-offered">
          {t('The link you followed carries a session. Nothing has been changed yet.')}
        </p>
      )}
      {!offered && (
        <section aria-labelledby="session-save-title">
          <h3 id="session-save-title" className="text-xs font-bold text-ink">
            {t('This session')}
          </h3>
          {open && <Save />}
        </section>
      )}
      <section
        aria-labelledby="session-open-title"
        className={offered ? undefined : 'mt-4 border-t border-line pt-4'}
      >
        <h3 id="session-open-title" className="text-xs font-bold text-ink">
          {t('Open a session')}
        </h3>
        <Open
          offered={offered}
          onDone={() => {
            forget();
            useUi.getState().setPanel(null);
          }}
          // Turned down, a link's session is dealt with: the dialog is the
          // ordinary one again, and a reload does not offer it a second time.
          onDecline={forget}
        />
      </section>
    </Dialog>
  );
}
