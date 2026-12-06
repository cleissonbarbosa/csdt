/**
 * The files the platform, its incidents and its Cedar policies come from:
 * what is in use, a way to save it, and a way to put others in its place.
 *
 * Files are staged first. The server says what applying them would give, or
 * what is wrong and in which file, before anything changes; it is the same
 * check a workspace directory gets when the server starts.
 */
import type {
  InventorySelection,
  InventorySurvey,
  SortedFile,
  WorkspaceCheck,
  WorkspaceFile,
  WorkspaceStatus,
} from '@aegis/contracts';
import { useQuery } from '@tanstack/react-query';
import { Download, FileUp, FolderUp, RotateCcw } from 'lucide-react';
import { useEffect, useRef, useState, type DragEvent, type ReactNode } from 'react';

import { actions } from '@/app/actions';
import { HOST, KEPT } from '@/app/host';
import { queryKeys } from '@/app/queryClient';
import { Button } from '@/components/ui/Button';
import { Dialog } from '@/components/ui/Dialog';
import { t } from '@/i18n';
import { tr } from '@/i18n/rich';
import { cn } from '@/lib/cn';
import { formatPercent } from '@/lib/format';
import { api, ApiError } from '@/providers/api';
import { useUi } from '@/stores/ui';

import { Board } from './Board';
import { CloudCommand } from './CloudCommand';
import { InventoryFilters } from './InventoryFilters';
import { PlatformRuns } from './PlatformRuns';
import { PolicyDiff } from './PolicyDiff';
import { download, fromDrop, fromInput, stage, type Picked, type Skipped } from './files';
import { withSelection } from './inventory';

const ORIGIN: Record<WorkspaceStatus['origin'], string> = {
  bundled: t('The platform that ships with AEGIS.'),
  startup: t('The workspace this server was started with.'),
  imported: HOST.imported,
};

/** Where the files in use came from, and whether a restart keeps them. */
function originOf(workspace: WorkspaceStatus): string {
  return workspace.origin === 'imported' && workspace.kept
    ? KEPT.importKept
    : ORIGIN[workspace.origin];
}

const code = (children: ReactNode) => <span className="code">{children}</span>;

function message(error: unknown): string {
  return error instanceof ApiError ? error.message : t('Something went wrong.');
}

/** What a set of files amounts to: the platforms, the incidents, the policies. */
function Contents({ workspace }: { workspace: WorkspaceStatus }) {
  const platforms = workspace.topologies.length;
  const scenarios = workspace.scenarioIds.length;
  const recordings = workspace.recordingIds.length;
  const policies = workspace.policyCount;
  const unavailable = workspace.unavailable.length;
  const rows: [string, ReactNode][] = [
    [
      t(platforms === 1 ? '{n} platform' : '{n} platforms', { n: platforms }),
      workspace.topologies
        .map(
          (topology) =>
            `${topology.name} (${t(topology.nodeCount === 1 ? '{n} service' : '{n} services', {
              n: topology.nodeCount,
            })})`,
        )
        .join(', '),
    ],
    [
      t(scenarios === 1 ? '{n} scenario' : '{n} scenarios', { n: scenarios }),
      <span key="scenarios" className="code">
        {workspace.scenarioIds.join(', ')}
      </span>,
    ],
    [
      t(recordings === 1 ? '{n} recording' : '{n} recordings', { n: recordings }),
      <span key="recordings" className="code">
        {workspace.recordingIds.join(', ')}
      </span>,
    ],
    [
      t(policies === 1 ? '{n} Cedar policy' : '{n} Cedar policies', { n: policies }),
      t('Cedar denies {share} of ordinary requests', {
        share: formatPercent(workspace.baselineDenyFraction),
      }),
    ],
  ];
  return (
    <>
      <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-[11px]">
        {rows.map(([label, value]) => (
          <div key={label} className="contents">
            <dt className="text-ink">{label}</dt>
            <dd className="min-w-0 break-words text-ink-dim">{value}</dd>
          </div>
        ))}
      </dl>
      {workspace.unavailable.length > 0 && (
        <div className="mt-2 text-[11px] text-ink-dim" data-testid="workspace-unavailable">
          <p className="text-ink">
            {t(
              unavailable === 1
                ? '{n} scenario cannot run on a platform'
                : '{n} scenarios cannot run on a platform',
              { n: unavailable },
            )}
          </p>
          <ul className="mt-1 space-y-0.5">
            {workspace.unavailable.map((entry) => (
              <li key={`${entry.scenarioId}:${entry.topologyId}`}>
                {tr('<c>{scenario}</c> on <c>{topology}</c>: {reason}', {
                  c: code,
                  scenario: entry.scenarioId,
                  topology: entry.topologyId,
                  // Why, as the server's check wrote it.
                  reason: entry.reason,
                })}
              </li>
            ))}
          </ul>
        </div>
      )}
      {workspace.ignored.length > 0 && (
        <p className="mt-2 text-[11px] text-ink-faint">
          {tr('Not read: <c>{files}</c>', { c: code, files: workspace.ignored.join(', ') })}
        </p>
      )}
    </>
  );
}

function Problem({ children }: { children: ReactNode }) {
  return (
    <p
      role="alert"
      className="rounded-control border border-critical/40 bg-critical/10 px-2 py-1.5 text-[11px] leading-relaxed text-critical"
      data-testid="workspace-problem"
    >
      {children}
    </p>
  );
}

/** The answer to "what would these files give?", for the files it was asked about. */
type Checked = { files: WorkspaceFile[]; outcome: WorkspaceCheck | string };

function Import() {
  const [staged, setStaged] = useState<WorkspaceFile[]>([]);
  const [skipped, setSkipped] = useState<Skipped[]>([]);
  const [checked, setChecked] = useState<Checked | null>(null);
  const [failure, setFailure] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [over, setOver] = useState(false);
  const filesInput = useRef<HTMLInputElement>(null);
  const folderInput = useRef<HTMLInputElement>(null);

  // Ask about the staged files a moment after they stop changing. An answer
  // is kept with the files it is about, so a late one for an earlier set is
  // never shown against the current one.
  useEffect(() => {
    if (staged.length === 0) return;
    let stale = false;
    const timer = setTimeout(() => {
      api.checkWorkspace(staged).then(
        (outcome) => !stale && setChecked({ files: staged, outcome }),
        (error: unknown) => !stale && setChecked({ files: staged, outcome: message(error) }),
      );
    }, 150);
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  }, [staged]);

  // Files written in the page (a draft from a capture) are staged as they
  // are handed over, with what the page says of them shown above the list.
  const offer = useUi((state) => state.importOffer);
  const [offered, setOffered] = useState<string[]>([]);
  useEffect(() => {
    if (!offer) return;
    setStaged(offer.files);
    setOffered(offer.notes);
    setSkipped([]);
    setFailure(null);
    useUi.getState().takeImportOffer();
  }, [offer]);

  const outcome = checked?.files === staged ? checked.outcome : null;
  const valid = typeof outcome === 'object' && outcome?.valid === true;

  // What the server last said of each cloud inventory among the files. It
  // is kept while the next answer is on its way, so the filters stay under
  // the hand that is using them, and dropped with the file it is about.
  const [surveys, setSurveys] = useState<InventorySurvey[]>([]);
  useEffect(() => {
    if (outcome !== null && typeof outcome === 'object') setSurveys(outcome.inventories ?? []);
  }, [outcome]);
  const surveyed = surveys.filter((survey) => staged.some((file) => file.path === survey.path));
  // Where the server last said each file goes, kept the same way while the
  // next answer is on its way, so a file does not jump out of its slot.
  const [sorted, setSorted] = useState<SortedFile[]>([]);
  useEffect(() => {
    if (outcome !== null && typeof outcome === 'object') setSorted(outcome.sorted ?? []);
  }, [outcome]);
  const select = (path: string, selection: InventorySelection) =>
    setStaged((files) =>
      files.map((file) =>
        file.path === path ? { ...file, text: withSelection(file.text, selection) } : file,
      ),
    );

  const add = async (picked: Picked[]) => {
    if (picked.length === 0) return;
    const result = await stage(staged, picked);
    setFailure(null);
    setSkipped(result.skipped);
    setStaged(result.files);
  };
  const clear = () => {
    setStaged([]);
    setSkipped([]);
    setFailure(null);
    setOffered([]);
  };
  const drop = (event: DragEvent) => {
    event.preventDefault();
    setOver(false);
    void fromDrop(event.dataTransfer).then(add);
  };
  const startFromCurrent = async () => {
    setBusy(true);
    try {
      const bundle = await api.exportWorkspace();
      // What was added by hand stays on top of what is in use.
      const mine = new Set(staged.map((file) => file.path));
      setStaged([...bundle.files.filter((file) => !mine.has(file.path)), ...staged]);
      setFailure(null);
    } catch (error) {
      setFailure(message(error));
    }
    setBusy(false);
  };
  const apply = async () => {
    setBusy(true);
    const result = await actions.importWorkspace(staged);
    setBusy(false);
    if (result instanceof ApiError) {
      setFailure(result.message);
      return;
    }
    clear();
    // Out of the way: the model is what changed.
    useUi.getState().setPanel(null);
  };

  return (
    <section aria-labelledby="workspace-import">
      <h3 id="workspace-import" className="text-xs font-bold text-ink">
        {t('Import')}
      </h3>
      <p className="mt-1 text-xs leading-relaxed text-ink-dim">
        {tr(
          'A topology, scenarios, recordings, Cedar policies, entities, a catalogue, a whole workspace folder, or a file saved from here. Each kind of file you add replaces that part of {started}; the rest stays. A Compose file (<c>.yml</c>) is read as a topology: its services and what each depends on are taken from it, and its traffic and latencies, which it does not state, are defaults.',
          { c: code, started: HOST.started },
        )}
      </p>

      <div
        onDragOver={(event) => {
          event.preventDefault();
          setOver(true);
        }}
        onDragLeave={() => setOver(false)}
        onDrop={drop}
        className={cn(
          'mt-3 flex flex-wrap items-center gap-2 rounded-control border border-dashed border-line-strong px-3 py-3 transition-colors',
          over && 'bg-raised',
        )}
        data-testid="workspace-drop"
      >
        <Button
          size="sm"
          icon={<FileUp size={12} aria-hidden />}
          onClick={() => filesInput.current?.click()}
        >
          {t('Choose files')}
        </Button>
        <Button
          size="sm"
          icon={<FolderUp size={12} aria-hidden />}
          onClick={() => folderInput.current?.click()}
        >
          {t('Choose a folder')}
        </Button>
        <span className="text-[11px] text-ink-faint">{t('or drop them here')}</span>
        <input
          ref={filesInput}
          type="file"
          multiple
          hidden
          accept=".json,.cedar,.cedarschema,.yml,.yaml"
          aria-label={t('Files to import')}
          data-testid="workspace-files"
          onChange={(event) => {
            void add(fromInput(event.target.files ?? []));
            // The same file can be picked again after it is edited.
            event.target.value = '';
          }}
        />
        <input
          ref={folderInput}
          type="file"
          multiple
          hidden
          aria-label={t('Folder to import')}
          data-testid="workspace-folder"
          // Not in React's types; every current browser has it.
          {...({ webkitdirectory: '' } as object)}
          onChange={(event) => {
            void add(fromInput(event.target.files ?? []));
            event.target.value = '';
          }}
        />
      </div>
      <button
        type="button"
        className="mt-1.5 text-[11px] text-ink-dim underline decoration-line-strong underline-offset-2 hover:text-ink hover:decoration-ink disabled:opacity-40"
        disabled={busy}
        onClick={() => void startFromCurrent()}
        data-testid="workspace-start-from-current"
      >
        {t('Start from the files in use, to add to them')}
      </button>
      <CloudCommand />

      {skipped.length > 0 && (
        <p className="mt-2 text-[11px] text-ink-faint" data-testid="workspace-skipped">
          {tr('Left out: {files}', {
            files: skipped.map((entry, i) => (
              <span key={entry.path}>
                {i > 0 && '; '}
                <span className="code">{entry.path}</span> ({entry.reason})
              </span>
            )),
          })}
        </p>
      )}

      {staged.length > 0 && offered.length > 0 && (
        <ul
          className="mt-3 list-disc space-y-1 pl-4 text-[11px] leading-relaxed text-ink-dim"
          data-testid="workspace-offer"
        >
          {offered.map((note) => (
            <li key={note}>{note}</li>
          ))}
        </ul>
      )}

      {staged.length > 0 && (
        <>
          <Board
            staged={staged}
            sorted={sorted}
            answered={outcome !== null}
            onRemove={(file) => setStaged(staged.filter((other) => other !== file))}
          />

          {surveyed.map((survey) => (
            <InventoryFilters
              key={survey.path}
              survey={survey}
              onSelect={(selection) => select(survey.path, selection)}
            />
          ))}

          <div className="mt-3" role="status" aria-live="polite" data-testid="workspace-check">
            {outcome === null ? (
              <p className="text-[11px] text-ink-faint">{t('Checking…')}</p>
            ) : typeof outcome === 'string' ? (
              <Problem>{outcome}</Problem>
            ) : outcome.workspace ? (
              <div data-valid="true">
                <p className="mb-1.5 text-xs text-ink">
                  {t('These files are valid. Applying them gives:')}
                </p>
                <Contents workspace={outcome.workspace} />
                <PolicyDiff files={staged} />
                <PlatformRuns
                  staged={staged}
                  files={outcome.workspace}
                  onLeave={(applied) => {
                    // Applied files are no longer waiting to be.
                    if (applied) clear();
                    useUi.getState().setPanel(null);
                  }}
                />
              </div>
            ) : (
              <Problem>
                {outcome.problem?.path && (
                  <>
                    <span className="code font-bold">{outcome.problem.path}</span>:{' '}
                  </>
                )}
                {outcome.problem?.message ?? t('These files are not a valid workspace.')}
              </Problem>
            )}
          </div>

          {failure && (
            <div className="mt-2">
              <Problem>{failure}</Problem>
            </div>
          )}
          <div className="mt-3 flex items-center gap-2">
            <Button
              variant="primary"
              disabled={!valid || busy}
              onClick={() => void apply()}
              data-testid="workspace-apply"
            >
              {t('Apply')}
            </Button>
            <Button disabled={busy} onClick={clear}>
              {t('Clear')}
            </Button>
            <span className="text-[11px] text-ink-faint">
              {t('Applying starts a new timeline for everyone connected.')}
            </span>
          </div>
        </>
      )}
      {staged.length === 0 && failure && (
        <div className="mt-2">
          <Problem>{failure}</Problem>
        </div>
      )}
    </section>
  );
}

export function WorkspaceDialog() {
  const open = useUi((state) => state.openPanel === 'workspace');
  const setPanel = useUi((state) => state.setPanel);
  const { data: workspace, error } = useQuery({
    queryKey: queryKeys.workspace,
    queryFn: api.workspace,
    enabled: open,
  });
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);

  const save = async () => {
    setBusy(true);
    try {
      download(await api.exportWorkspace());
      setFailure(null);
    } catch (cause) {
      setFailure(message(cause));
    }
    setBusy(false);
  };
  const reset = async () => {
    setBusy(true);
    const result = await actions.resetWorkspace();
    setBusy(false);
    setFailure(result instanceof ApiError ? result.message : null);
  };

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => setPanel(next ? 'workspace' : null)}
      title={t('Platform files')}
      description={t(
        'The platform, its incidents and its Cedar policies are read from files. Yours can take their place. What is shown stays a simulation of whatever they describe.',
      )}
    >
      <section aria-labelledby="workspace-in-use" data-testid="workspace-in-use">
        <h3 id="workspace-in-use" className="text-xs font-bold text-ink">
          {t('In use')}
        </h3>
        {workspace ? (
          <div data-origin={workspace.origin}>
            <p className="mb-2 mt-1 text-xs leading-relaxed text-ink-dim">
              {originOf(workspace)}
              {workspace.origin !== 'bundled' && workspace.replaced.length > 0 && (
                <>
                  {' '}
                  {tr('From them: <c>{parts}</c>.', {
                    c: code,
                    parts: workspace.replaced.join(', '),
                  })}
                </>
              )}
            </p>
            {workspace.restoreProblem && (
              <div className="mb-2" data-testid="workspace-restore-problem">
                {/* The reason is shown as the server or the engine wrote it. */}
                <Problem>{KEPT.notRestored(workspace.restoreProblem)}</Problem>
              </div>
            )}
            <Contents workspace={workspace} />
            <div className="mt-3 flex flex-wrap items-center gap-2">
              <Button
                size="sm"
                icon={<Download size={12} aria-hidden />}
                disabled={busy}
                onClick={() => void save()}
                data-testid="workspace-export"
              >
                {t('Save as one file')}
              </Button>
              {workspace.origin === 'imported' && workspace.importEnabled && (
                <Button
                  size="sm"
                  icon={<RotateCcw size={12} aria-hidden />}
                  disabled={busy}
                  onClick={() => void reset()}
                  data-testid="workspace-reset"
                  title={
                    workspace.kept
                      ? t('The files kept in the database are forgotten as well.')
                      : undefined
                  }
                >
                  {t('Return to {started}', { started: HOST.started })}
                </Button>
              )}
              {workspace.origin !== 'imported' &&
                workspace.restoreProblem &&
                workspace.importEnabled && (
                  <Button
                    size="sm"
                    icon={<RotateCcw size={12} aria-hidden />}
                    disabled={busy}
                    onClick={() => void reset()}
                    data-testid="workspace-forget-kept"
                  >
                    {t('Forget the kept files')}
                  </Button>
                )}
            </div>
          </div>
        ) : (
          <p className="mt-1 text-xs text-ink-faint">{error ? message(error) : HOST.asking}</p>
        )}
        {failure && (
          <div className="mt-2">
            <Problem>{failure}</Problem>
          </div>
        )}
      </section>

      <div className="mt-4 border-t border-line pt-4">
        {workspace?.importEnabled === false ? (
          <p className="text-xs leading-relaxed text-ink-dim" data-testid="workspace-import-off">
            {tr(
              'Importing is switched off on this server (<c>AEGIS_IMPORT=off</c>). Files can still be saved from here and given to it when it starts, with <c>AEGIS_WORKSPACE</c>.',
              { c: code },
            )}
          </p>
        ) : (
          <Import />
        )}
      </div>
    </Dialog>
  );
}
