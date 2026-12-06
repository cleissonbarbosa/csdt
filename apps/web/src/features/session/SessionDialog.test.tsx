/**
 * Sessions kept by name on a server with a database (`AEGIS_DATABASE`): the
 * dialog says nothing of them on a server without one, and with one it
 * saves, lists, shows and deletes them through the API. The server's
 * answers are real server output (contract samples).
 */
import type { SavedSessions } from '@aegis/contracts';
import { QueryClientProvider } from '@tanstack/react-query';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { queryClient } from '@/app/queryClient';
import { ApiError } from '@/providers/api';
import { useNotices } from '@/stores/notices';
import { useUi } from '@/stores/ui';
import * as fixtures from '@/test/fixtures';

const api = vi.hoisted(() => ({
  session: vi.fn(),
  exportWorkspace: vi.fn(),
  savedSessions: vi.fn(),
  savedSession: vi.fn(),
  saveSession: vi.fn(),
  deleteSavedSession: vi.fn(),
  loadSession: vi.fn(),
}));
vi.mock('@/providers/api', async (original) => ({
  ...(await original<typeof import('@/providers/api')>()),
  api,
}));

const { SessionDialog } = await import('./SessionDialog');

function shown() {
  useUi.getState().setPanel('session');
  return render(
    <QueryClientProvider client={queryClient}>
      <SessionDialog />
    </QueryClientProvider>,
  );
}

beforeEach(() => {
  queryClient.clear();
  useUi.setState(useUi.getInitialState(), true);
  useNotices.setState({ notices: [] });
  for (const mock of Object.values(api)) mock.mockReset();
  api.session.mockResolvedValue(fixtures.session());
});

describe('a server without a database', () => {
  it('offers no saving on the server and lists nothing', async () => {
    api.savedSessions.mockResolvedValue(fixtures.savedSessionsOff());
    shown();
    await screen.findByTestId('session-save');
    await waitFor(() => expect(api.savedSessions).toHaveBeenCalled());
    expect(screen.queryByTestId('session-keep')).toBeNull();
    expect(screen.queryByTestId('session-saved')).toBeNull();
    expect(screen.queryByText('Saved on this server')).toBeNull();
    expect(screen.queryByTestId('session-keep-problem')).toBeNull();
  });
});

describe('a host that was to keep sessions and cannot', () => {
  it('says why, as the engine wrote it, and offers no saving', async () => {
    const problem =
      'This site is open in another tab, which keeps the saved sessions and the last import.';
    api.savedSessions.mockResolvedValue({ ...fixtures.savedSessionsOff(), problem });
    shown();
    const said = await screen.findByTestId('session-keep-problem');
    expect(said).toHaveTextContent(`Sessions are not kept: ${problem}`);
    expect(screen.queryByTestId('session-keep')).toBeNull();
    expect(screen.queryByTestId('session-saved')).toBeNull();
  });
});

describe('a server with a database', () => {
  it('saves the session on screen under the name given', async () => {
    const empty: SavedSessions = { ...fixtures.savedSessions(), sessions: [] };
    api.savedSessions.mockResolvedValueOnce(empty).mockResolvedValue(fixtures.savedSessions());
    const [saved] = fixtures.savedSessions().sessions;
    api.saveSession.mockResolvedValue(saved);
    shown();

    const form = await screen.findByTestId('session-keep');
    const button = within(form).getByTestId('session-keep-save');
    expect(button).toBeDisabled();
    expect(form).toHaveTextContent('anyone who reaches the server can open it');

    await userEvent.type(within(form).getByTestId('session-keep-name'), '  Front desk, at rest ');
    await userEvent.click(button);

    await waitFor(() => expect(api.saveSession).toHaveBeenCalledTimes(1));
    const [name, file] = api.saveSession.mock.calls[0] as [string, { format: string }];
    // The server trims the name; the page sends what was typed.
    expect(name).toBe('  Front desk, at rest ');
    expect(file.format).toBe('aegis-session');
    // The bundled platform travels without its files.
    expect(api.exportWorkspace).not.toHaveBeenCalled();
    await waitFor(() =>
      expect(useNotices.getState().notices.map((notice) => notice.message)).toContain(
        'Session saved on this server as “Front desk, at rest”.',
      ),
    );
    // The list is asked for again and now holds what was saved.
    const list = await screen.findByTestId('session-saved');
    expect(within(list).getAllByTestId('session-saved-item')).toHaveLength(1);
    expect(within(form).getByTestId('session-keep-name')).toHaveValue('');
  });

  it('says why the server refused to save', async () => {
    api.savedSessions.mockResolvedValue(fixtures.savedSessions());
    api.saveSession.mockRejectedValue(
      new ApiError(409, 'storage_full', 'at most 100 sessions are kept; delete one first'),
    );
    shown();
    const form = await screen.findByTestId('session-keep');
    await userEvent.type(within(form).getByTestId('session-keep-name'), 'one more');
    await userEvent.click(within(form).getByTestId('session-keep-save'));
    expect(
      await screen.findByText('at most 100 sessions are kept; delete one first'),
    ).toBeVisible();
  });

  it('lists what is kept and shows one before anything is opened', async () => {
    api.savedSessions.mockResolvedValue(fixtures.savedSessions());
    api.savedSession.mockResolvedValue(fixtures.savedSession());
    shown();

    const list = await screen.findByTestId('session-saved');
    const [item] = within(list).getAllByTestId('session-saved-item');
    if (!item) throw new Error('one session is listed');
    expect(item).toHaveTextContent('Front desk, at rest');
    expect(item).toHaveTextContent('front-desk');
    expect(item).toHaveTextContent('UTC');
    expect(item).not.toHaveTextContent('with its platform files');

    await userEvent.click(within(item).getByTestId('session-saved-pick'));
    expect(api.savedSession).toHaveBeenCalledWith(1);
    const open = await screen.findByTestId('session-open-confirm');
    expect(screen.getByText('This session holds:')).toBeVisible();
    // Looking at it opens nothing: the timeline is replaced only when asked.
    expect(api.loadSession).not.toHaveBeenCalled();
    expect(open).toHaveTextContent('Open this session');
  });

  it('deletes one only once it is confirmed', async () => {
    api.savedSessions.mockResolvedValue(fixtures.savedSessions());
    api.deleteSavedSession.mockResolvedValue({ ...fixtures.savedSessions(), sessions: [] });
    shown();

    const list = await screen.findByTestId('session-saved');
    const remove = () => within(list).getByRole('button', { name: 'Delete “Front desk, at rest”' });
    await userEvent.click(remove());
    expect(api.deleteSavedSession).not.toHaveBeenCalled();
    await userEvent.click(within(list).getByRole('button', { name: 'Keep it' }));
    expect(within(list).getByTestId('session-saved-pick')).toBeVisible();

    await userEvent.click(remove());
    await userEvent.click(within(list).getByTestId('session-saved-delete-confirm'));
    expect(api.deleteSavedSession).toHaveBeenCalledWith(1);
    // The server's answer is the list; with nothing left, nothing is shown.
    await waitFor(() => expect(screen.queryByTestId('session-saved')).toBeNull());
  });
});
