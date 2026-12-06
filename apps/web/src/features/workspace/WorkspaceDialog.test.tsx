/**
 * What the import dialog says of the files in use when the server keeps an
 * import in its database (`AEGIS_DATABASE`): that a restart keeps them, and
 * why the kept files were not opened again, with a way to forget them.
 * The status is real server output (a contract sample) with the fields of
 * a server that has a database set.
 */
import type { WorkspaceStatus } from '@aegis/contracts';
import { QueryClientProvider } from '@tanstack/react-query';
import { act, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { queryClient } from '@/app/queryClient';
import { useNotices } from '@/stores/notices';
import { useUi } from '@/stores/ui';
import * as fixtures from '@/test/fixtures';

const api = vi.hoisted(() => ({
  workspace: vi.fn(),
  checkWorkspace: vi.fn(),
  importWorkspace: vi.fn(),
  exportWorkspace: vi.fn(),
  diffWorkspace: vi.fn(),
  resetWorkspace: vi.fn(),
  scenarios: vi.fn(),
}));
vi.mock('@/providers/api', async (original) => ({
  ...(await original<typeof import('@/providers/api')>()),
  api,
}));

const { WorkspaceDialog } = await import('./WorkspaceDialog');

async function shown(status: WorkspaceStatus) {
  api.workspace.mockResolvedValue(status);
  render(
    <QueryClientProvider client={queryClient}>
      <WorkspaceDialog />
    </QueryClientProvider>,
  );
  act(() => useUi.getState().setPanel('workspace'));
  const dialog = await screen.findByRole('dialog', { name: 'Platform files' });
  await within(dialog).findByText('In use');
  return dialog;
}

beforeEach(() => {
  queryClient.clear();
  useUi.setState(useUi.getInitialState(), true);
  useNotices.setState({ notices: [] });
  for (const mock of Object.values(api)) mock.mockReset();
  api.scenarios.mockResolvedValue(fixtures.scenarios());
});

describe('an import the server keeps', () => {
  it('says an import is gone after a restart when nothing keeps it', async () => {
    const dialog = await shown({ ...fixtures.workspace(), origin: 'imported', kept: false });
    expect(dialog).toHaveTextContent('gone when it restarts');
    expect(within(dialog).queryByTestId('workspace-restore-problem')).toBeNull();
  });

  it('says a restart opens on the kept files again', async () => {
    const dialog = await shown({ ...fixtures.workspace(), origin: 'imported', kept: true });
    expect(dialog).toHaveTextContent('opens on them again when it restarts');
    expect(dialog).not.toHaveTextContent('gone when it restarts');
    expect(within(dialog).getByTestId('workspace-reset')).toHaveAttribute(
      'title',
      'The files kept in the database are forgotten as well.',
    );
  });

  it('says why the kept files were not opened, and forgets them when asked', async () => {
    const reason = 'topology.json: the file is not JSON';
    const status: WorkspaceStatus = {
      ...fixtures.workspace(),
      kept: true,
      restoreProblem: reason,
    };
    api.resetWorkspace.mockResolvedValue({ ...status, restoreProblem: undefined });
    const dialog = await shown(status);

    const problem = within(dialog).getByTestId('workspace-restore-problem');
    expect(problem).toHaveTextContent(
      `The files kept from the last import were not opened again when the server started: ${reason}`,
    );
    // What is in use is what the server started with, and says so.
    expect(dialog).not.toHaveTextContent('opens on them again');
    expect(within(dialog).queryByTestId('workspace-reset')).toBeNull();

    await userEvent.click(within(dialog).getByTestId('workspace-forget-kept'));
    await waitFor(() => expect(api.resetWorkspace).toHaveBeenCalledTimes(1));
  });

  it('offers nothing to forget where importing is switched off', async () => {
    const dialog = await shown({
      ...fixtures.workspace(),
      importEnabled: false,
      kept: true,
      restoreProblem: 'importing is switched off on this server (AEGIS_IMPORT)',
    });
    expect(within(dialog).getByTestId('workspace-restore-problem')).toBeVisible();
    expect(within(dialog).queryByTestId('workspace-forget-kept')).toBeNull();
  });
});
