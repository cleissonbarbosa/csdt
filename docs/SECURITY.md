# Security model

The AEGIS simulator runs on synthetic data and can change nothing in an
external system. Besides what an explicitly connected local instance
reports (labelled `live`), the one thing it shows that is not synthetic is an
[incident capture](CAPTURES.md): a real incident read by the browser from a
file, which it sends nowhere. Capture files are written separately, by
scripts an operator runs on their own machine with their own access, and
those scripts only read; AEGIS never runs them. The same holds for a [cloud
inventory](INVENTORY.md), the file a platform can be read from. This document
states the boundaries that make that true and how each one is enforced.

## What AEGIS cannot do

| Boundary                                      | How it is enforced                                                                                                                                                                                                                                                                                                                                                                                       |
| --------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **No real attacks.**                          | Scenarios are declarative data that change numbers inside the simulation engine. The `simulation` and `incidents` modules perform no I/O.                                                                                                                                                                                                                                                                |
| **No network scanning.**                      | No code in AEGIS scans a host or a port. The live adapter sends fixed HTTP requests (cedar-agent's health check and its policy, data and `is_authorized` endpoints) to the single target configured for it, through `guard.rs`.                                                                                                                                                                          |
| **No infrastructure changes.**                | The server, the engine and the page contain no cloud SDK and hold no cloud credential. The capture exporters and the inventory collectors in `scripts/` run on the operator's own machine, call read operations only (listed in [CAPTURES.md](CAPTURES.md) and [INVENTORY.md](INVENTORY.md)), and write no credential, token, backend address or provider identifier into a file; AEGIS never runs them. |
| **No outbound connections by default.**       | Demo Mode makes none. Integrations must be configured on the server _and_ switched on by the operator.                                                                                                                                                                                                                                                                                                   |
| **No remote targets.**                        | Live adapters accept loopback targets only, unless a host is explicitly allow-listed.                                                                                                                                                                                                                                                                                                                    |
| **No third-party requests from the browser.** | Fonts and scripts are bundled; the deployed CSP is `default-src 'self'`.                                                                                                                                                                                                                                                                                                                                 |

## Data

All bundled simulation data is synthetic, including services, metrics,
incidents, principals and policies. The web build also bundles two incident
captures that are not synthetic: a hand transcription of Google Cloud's
public report on the incident of 12 June 2025, and aggregates of the RCAEval
0.2.0 Online Boutique benchmark. Each names its source; neither reaches the
server or the simulation's timeline.

Every piece of data carries a provenance label from where it is produced to
the pixel: `synthetic` (the simulation), `live` (a connected local instance)
or `recording` (an incident capture, read in the browser and labelled as not
simulated). Nothing the simulation produces is labelled `recording` or
`live`.

**An incident capture stays in the tab.** A file is read in the page (at most
12 MiB), checked against the capture format and held in memory; it is not
uploaded, not written to storage and gone on reload. A capture is not a
workspace and is never placed on the simulation's timeline: while one is
open, nothing in the interface acts on the simulation. A bundled capture is
part of the build and loaded from it when opened. A capture's source link
must be `https` and is a link the viewer follows, not a request the page
makes. A capture can name a real system (service names, and in a CloudWatch
capture an ARN with an account ID), so it is shared as the operator decides.

**A draft is the one thing that leaves a capture, and only when asked.**
**Draft a platform from this capture** writes a topology in the page from
the capture's service names, the calls between them and the rates it
measured, leaves the capture and stages the file in the import dialog.
Staging sends it to the server to be checked, as it does any file, and
applying it shows it to everyone connected, as any import does. Nothing
else of the capture goes with it: no sample series, no event, no note, no
source link, no ARN. On a server other people reach, draft a capture of a
real system only if its service names may be seen there; the static site
keeps the draft in the tab.

AEGIS collects no telemetry about its users and, unless an operator gives
the server a database ("Database", below), stores nothing outside the
browser. There, `localStorage` holds the settings (`aegis.settings.v1`) and
the guide's progress (`aegis.guide.v1`: whether the orientation card was
seen, and which challenges were answered); on the static site the service
worker also keeps the build's own files in Cache Storage, and IndexedDB
holds the engine's database: the last import and the sessions saved by name
("In the browser", below).

## Workspace

A workspace ([WORKSPACE.md](WORKSPACE.md)) is the one place AEGIS takes
topologies, scenarios and policies it was not built with. It arrives in two
ways, and both go through the same code and the same checks.

**From a directory, at start-up.** `AEGIS_WORKSPACE` is unset by default. The
directory (or bundle file) it names is read once, before the listener is
bound. This is the only place the server reads the file system, and it is
configuration: whoever can write the directory already controls how the server
starts.

**Through the API, while running.** The interface can check and import files
it holds in the browser. This is what the route can and cannot do:

- **It receives content, never a path to open.** The request carries each
  file's text. A file's declared path only says which part of the workspace it
  belongs to; nothing derived from a request is ever opened, listed or
  written. An import is held in memory and is gone when the server restarts,
  unless the server has a database ("Database", below), which keeps its files
  to open on them again.
- **It is checked before it is applied.** The files are parsed, validated and
  compiled exactly as a directory is at start-up. If anything is wrong the
  import is refused with the file and the reason, and what is running is not
  touched. `POST /demo/workspace/check` does the same without applying.
- **It is bounded.** The routes that take files (check, diff, preview,
  import, and the comparison of platforms) accept 8 MiB instead of 16 KiB, at most
  256 files of at most 4 MiB each, under the same per-client limit as every
  other mutation. Parsing and compiling run off the async workers.
- **It replaces what everyone sees.** There is one simulation. Whoever can
  reach the API can already start an incident or reset the timeline for
  everyone connected; an import is in that class, and goes further: it
  replaces the platform, the scenarios and the policies on show. On a server
  that others share, switch it off with `AEGIS_IMPORT=off`. The routes that
  take files and the reset (`check`, `diff`, `preview`, `import`,
  `experiments/platforms`, `reset`) then answer 403, and the interface says
  so.
- **It can always be undone.** `POST /demo/workspace/reset` returns to what
  the server was started with, which an import never modifies.

Whichever way it arrives, a workspace is held to this:

- **Bounded.** 4 MiB per file, 64 files of a kind, 2 000 services and
  20 000 connections per topology, 512 policies, scenarios of at most 30
  virtual minutes. Files are parsed into typed structures that reject unknown
  fields, and numbers outside their range are refused before anything runs.
- **A Compose file is read, not run.** A `docker-compose.yml` given as a
  topology is parsed as text for its services, what each depends on, what is
  published and the image names. No image is pulled, nothing is built or
  started, no `env_file`, `extends` or `include` is followed, and no
  variable is substituted. Two things the YAML parser does not bound are
  checked before it is given the text: a file whose values nest more than 64
  deep is refused, because the parser follows each level by calling itself,
  and so is one whose aliases would write out to more than 100 000 values.
  What comes out is a topology like any other, held to everything here.
- **A cloud inventory is read, not fetched.** A file that says it is one
  (`"kind": "aegis-cloud-inventory"`) is parsed as text for the resources it
  lists and the connections it states. No provider is asked anything, by the
  server or by the page: the file was written beforehand, by a script the
  operator ran. It lists at most 10 000 resources and 50 000 relations in the
  4 MiB every file is held to, and what it brings must fit a topology. Its
  selection is data like the rest of it: a list of what to bring. After an
  import only the topology is kept; the tags, the networks and the notes of
  the file are not, and the file is not stored.
- **Data, not behaviour.** A scenario is a list of the eleven effects the
  engine understands, each a bounded number applied to a node or a connection
  of the model. No effect reads a file, opens a socket or runs anything, and
  the `simulation` and `incidents` modules perform no I/O with or without a
  workspace.
- **Provenance cannot be forged.** A topology must be labelled `synthetic`,
  because its figures are computed whatever platform it describes. A scenario
  may only announce alerts, authentication failures, mitigations and reroutes;
  a recording, and a session, may only start and stop scenarios and place
  and lift faults. An authorization decision cannot be written into a file:
  it comes from Cedar. Nothing a file holds, and nothing an incident capture
  reads, is placed on the simulation's timeline.
- **Cedar still decides.** Policies from a workspace are parsed and evaluated
  by `cedar-policy`. A flow is stopped at the authorizer only if Cedar denied
  its request.

Files in a workspace may describe a real system (a cloud inventory always
does), and two things follow.

- **They are served to whoever can reach the API.** The topology, the
  scenario texts, the source of every policy and the catalogue of principals
  and resources are what the interface displays, so the API returns them.
  AEGIS has no authentication (see [Deploying beyond
  localhost](#deploying-beyond-localhost)); keep a server with such a
  workspace on loopback or behind something that authenticates.
- **They are sent nowhere else**, with one exception that is opt-in twice: a
  connected cedar-agent started with `AEGIS_CEDAR_AGENT_SYNC=true` receives the
  policies and entities the embedded engine holds.

## Sessions, comparisons and reports

A few routes take or produce a timeline as data. None reads a file, none
takes an outcome, and what each can make the server do is bounded.

- **A session is a recording.** `GET /session` writes the timeline in use
  out as a topology id, a seed and the commands that were issued.
  `POST /demo/session/load` takes one and has the engine simulate it again.
  It is held to what a recording file is held to: it may start and stop
  scenarios and place and lift faults, with figures in range, on services
  and connections the topology has. A decision in it is refused. Session
  exports omit and count on-demand decisions. At most 512
  commands, 30 virtual minutes and 256 KiB, simulated off the async workers.
  Loading one replaces the timeline for everyone connected, as loading a
  bundled recording does.
- **A comparison touches nothing.** `POST /demo/experiments/compare`
  simulates one scenario twice on timelines of its own, bounded the same
  way, and answers with both. The timeline in use is not changed.
- **Nor does a comparison of platforms.**
  `POST /demo/experiments/platforms` takes files as an import does, builds
  them the same way under the same limits (8 MiB, the file and item counts
  of a workspace) and simulates one scenario on what is in use and on what
  they describe. Nothing is applied, and the route is off where importing
  is (`AEGIS_IMPORT=off`).
- **Nor do the questions about its limits.**
  `POST /demo/experiments/headroom` makes at most fifteen runs of 66
  virtual seconds (the platform at rest, nine multiples and five halvings)
  and `POST /demo/experiments/weak-points` one run of 64 virtual seconds
  per service, on a platform of at most 250 services. Neither takes a
  figure from the caller.
- **A trial touches nothing either.** `POST /demo/experiments/trial`
  simulates the platform at rest twice, sixty seconds each, once with one
  fault, and answers with what the engine recorded. The fault is held to
  what a fault placed by hand is held to.
- **Asking Cedar records nothing.** `POST /demo/authorization/explain` puts
  each policy in force to one request by itself, and
  `POST /demo/authorization/matrix` asks every request the catalogue
  describes (at most 20 000, off the async workers). Neither is placed on
  the timeline: there is no event, no decision in the list and no path on
  the model. Both take at most 32 policy ids to leave out.
- **A preview applies nothing.** `POST /demo/workspace/preview` builds the
  uploaded files as a check does and runs one of their platforms at rest
  for four virtual seconds, on a timeline of its own. It is one of the import
  routes: the same 8 MiB, and 403 with `AEGIS_IMPORT=off`.
- **A policy comparison applies nothing.** `POST /demo/workspace/diff`
  builds the uploaded files as a check does and has Cedar evaluate the
  catalogued requests, and every request the tracer can build (at most
  20 000), under both sets of policies. It is one of the import routes: the
  same 8 MiB, and 403 with `AEGIS_IMPORT=off`.
- **A report invents nothing.** `GET /incidents/{id}/report` is read from
  the events and samples already on the timeline. A relation it cannot find
  is reported as `unattributed`.
- **A link carries a session in its fragment.** The part of an address after
  `#` is not sent to a server. The page that opens such a link shows what
  the session holds and loads it only when asked: following a link never
  changes what is running. A session file that carries a platform's files is
  an import, with everything said above about imports.
- **The view is in the query string.** The arrangement and the selection are
  written into the address as they change
  (`?arrangement=regions&select=node:use-auth`). They are identifiers of the
  platform on show, which the API serves to anyone who can reach it, and
  opening such an address changes nothing on the server. So does
  `?challenge=<id>`, which opens the guide on one question; the questions
  answered are kept in the browser's own storage and sent nowhere. And so
  does `?capture=<id>`, which can only name a capture bundled with the build
  and opens it in the page (an id that names none is ignored); a capture
  read from a file is never named in the address.

## Database

`AEGIS_DATABASE` is unset by default, and then the server writes no file at
all. Set, it names one file of
[FerrousDB](https://github.com/cleissonbarbosa/FerrousDB), an embedded SQL
database compiled into the server, which keeps two things across restarts:

- **The files of the last import**, which the server opens on again when it
  starts, built and checked exactly as an import is. If they no longer build
  (a file this version refuses, or importing switched off since), the server
  starts on what it was given instead, leaves the kept files as they are,
  and says why: in `GET /workspace` (`restoreProblem`) and in the import
  dialog, which offers to forget them. Returning to what the server started
  with (`POST /demo/workspace/reset`) forgets them.
- **Sessions saved by name** from the session dialog: the same
  `aegis-session` file the page downloads, checked as one is loaded (a
  decision in it is refused) and, when it carries its platform's files,
  built as an import is before it is kept. `GET /saved-sessions` lists them,
  `GET /saved-sessions/{id}` returns one, and `POST /demo/saved-sessions/save`
  and `POST /demo/saved-sessions/delete` add and remove one.

What holds it to this:

- **It keeps inputs, never outcomes.** Files and command lists only: no
  event, sample, decision or report is written, and nothing read back
  reaches the timeline except through the code that builds an import and
  the code that loads a session. Opening a saved session simulates it
  again, as opening a file does.
- **It is bounded.** At most 100 sessions and 64 MiB of them, a name of at
  most 120 characters and no control character, and the 8 MiB of an import
  per request. A save past a bound is refused (409) and writes nothing.
- **It is written before anything changes.** An import is written to the
  database before it is applied; if that fails, the import is refused and
  what is running is not touched.
- **Its statements are fixed.** The server lays out its three tables when
  the file is new; every statement after that goes through a connection
  that may not change the layout, drop a table, write without a condition
  or touch more than one row. A file with another layout is refused at
  start-up, and the server does not start.
- **The file is the server's.** It is opened by `store.rs` alone and never
  named by a request. Beside it FerrousDB writes its journal
  (`<file>.wal`): name a file in a directory only the server's user can
  write. In the container image that is `/data`, a volume the compose file
  shows how to mount; the root filesystem stays read-only.
- **Whoever can reach the API can read and delete what is kept.** There is
  no authentication and a saved session has no owner; the session dialog
  says so where a session is saved. Do not save, or name, a session with
  anything that should not be seen by everyone who reaches the server.
  `AEGIS_IMPORT=off` also refuses to save a session that carries files.

### In the browser

The static site keeps the same two things, with the same code: FerrousDB is
compiled into the engine's module with the rest of the server library, and
`store.rs` runs there in memory, with the same tables, statements, checks
and bounds. The page keeps the image of the database, the bytes of its
file, in the browser's IndexedDB, and hands it to the engine when the page
is loaded. What changes:

- **What is kept stays in the visitor's browser.** Nothing is sent
  anywhere; the site still requests nothing but its own files. Clearing the
  site's data in the browser deletes it, and nothing else does.
- **It belongs to an origin, not to a site.** Storage is per origin, and a
  static host may serve several sites from one: every project site of an
  account on GitHub Pages shares its `<account>.github.io` origin. The
  database is named after the path the site is served from
  (`aegis /<path>/`), so two builds of AEGIS keep apart, but any page of the
  origin can read or replace it. Save nothing there that the origin's other
  sites should not see. A replaced image gains nothing: it is checked as a
  file is when it is opened, and what it holds goes through the checks of an
  import and of a loaded session.
- **An image that cannot be opened is left alone.** One written by another
  layout, or not a FerrousDB file at all, is never rewritten: the page keeps
  nothing and the session dialog says why. Clearing the site's data starts
  again.
- **One tab keeps it at a time.** Each tab holds its own copy, and a copy
  written back over another's would lose what the other saved, so the first
  tab holds a lock (a Web Lock named like the database) for as long as it is
  open. A tab opened beside it keeps nothing, and its session dialog says
  why.
- **A change is written before it is answered.** If the browser refuses the
  write (its storage is full), the tab keeps nothing more from then on and
  says so; what the page said was saved before that is in the browser.

## Server

**Input validation.** Request bodies are deserialised into typed structures
that reject unknown fields. Identifiers are restricted to a conservative
character set and length; Cedar entity references and contexts are
length-bounded and parsed before use; bodies are capped at 16 KiB, except
those of a workspace check, comparison or import, which carry files and are
capped at 8 MiB, that of a session, capped at 256 KiB, and that of a
session saved by name, which may carry its platform's files, capped at
8 MiB.

**Rate limiting.** A per-client token bucket in front of every route, with a
small burst for mutations (40, refilling at 8/s) and a larger one for reads.
Concurrent stream subscribers are capped at 64.

**WebSocket.** Browsers do not apply CORS to WebSockets, so the handshake
checks `Origin` against the allow-list explicitly. Client messages are limited
in size (1 KiB) and rate (20/s); a client that keeps sending malformed
messages is disconnected. A slow consumer is dropped rather than buffered
without bound.

**CORS.** Only the origins in `AEGIS_ALLOWED_ORIGINS`; methods limited to
`GET` and `POST`.

**Response headers.** `X-Content-Type-Options: nosniff`, `X-Frame-Options:
DENY`, `Referrer-Policy: no-referrer`, `Cache-Control: no-store` and
`Content-Security-Policy: default-src 'none'; frame-ancestors 'none'` on every
API response.

**Logging.** Request logs contain method and path only: no query strings,
headers or bodies. Transport errors from integrations are reduced to a
category before being logged or returned, so configured URLs do not leak.

**Memory safety.** `unsafe` is forbidden crate-wide. History is bounded
(30 minutes of virtual time, 8 000 events) and so is every buffer that an
external party can fill.

## Integrations

Rules enforced in `apps/server/src/integrations/guard.rs`:

- `http`/`https` only, loopback only unless allow-listed.
- No credentials, path, query or fragment in a configured URL.
- 2 s timeouts, no redirects, no proxy from the environment, 512 KiB response
  cap.
- The single secret (an optional cedar-agent token) is read from the server's
  environment, redacted from debug output, and never sent to the browser or
  written to a log. A test asserts it does not appear in provider statuses.
- cedar-agent is used read-only unless `AEGIS_CEDAR_AGENT_SYNC=true`.

The server, the engine and the page use no ambient credentials of any kind
(no `gh` session, no cloud profile, no SSH agent). The two places a cloud
profile is used are scripts the operator runs:
`scripts/export-cloudwatch-capture.py`, through the AWS CLI, and
`scripts/export-cloud-inventory.py`, through the AWS, Google Cloud or Oracle
Cloud CLI. Each uses the profile, project or compartment the operator names
or, without one, the CLI's own default, hands the CLI a list of arguments
and never a line for a shell, and writes nothing of what the CLI is signed in
as into its file. `scripts/export-otel-capture.py` sends a
bearer token from `TEMPO_TOKEN` or `PROMETHEUS_TOKEN` only to an `https://`
URL or a loopback host, and stops before any request otherwise; it asks a
loopback host directly, never through a proxy from the environment, and
follows no redirect.

## Web client

**Content Security Policy** (set by the bundled nginx configuration):

```
default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline';
img-src 'self' data: blob:; font-src 'self'; connect-src 'self';
worker-src 'self' blob:; object-src 'none'; base-uri 'self';
form-action 'none'; frame-ancestors 'none'
```

`style-src 'unsafe-inline'` is the one relaxation, needed for element styles
set by the interface. The build inlines no assets, so `font-src` and
`script-src` stay at `'self'`. The policy was verified by loading the
containerised application in a browser and checking for violations.

Nothing in the page evaluates a string as code. The schema library would
compile its parsers that way if the policy let it; it is configured not to
try, so the policy has nothing to refuse.

**Response validation.** Every REST response and stream message is parsed
against the shared schemas before use; a message that violates the contract is
dropped and logged. Event text is rendered as text, never as HTML.

## Static site

`pnpm build:static` builds the application around the engine compiled to
WebAssembly (`apps/wasm`) instead of the server. It is the same code behind
the same routes, so everything above about what a file can and cannot do
holds there unchanged. What is different is where it runs.

- **It talks to nothing.** There is no API and no socket. The page requests
  its own files (scripts, styles, fonts, the model file, the engine module
  and, when one is opened, a bundled incident capture) and nothing else, and
  a test fails if it requests anything more.
- **The module cannot reach out.** It is built with no imports at all: no
  network, no clock, no storage, no DOM. Text goes in, text comes out, and
  the image of its database goes in and out as bytes, which the page keeps.
  This is checked on the built file, not assumed.
- **The live adapters do not exist in it.** The code that makes outbound
  requests is not compiled into the module, and the cedar-agent adapter is
  not listed. Asking for a decision from `cedar-agent` is refused, as it is on a
  server with none connected.
- **An import stays in the browser.** Files are checked by the same code as
  on the server and kept in the browser's own database, which opens on them
  again when the page is loaded ("In the browser", above). Nobody else
  shares the simulation, so there is nothing to switch off.
- **The policy travels in the page.** A static host sets no headers for it,
  so the build writes the policy into the document:

  ```
  default-src 'self'; script-src 'self' 'wasm-unsafe-eval';
  style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:;
  font-src 'self'; connect-src 'self'; worker-src 'self' blob:;
  object-src 'none'; base-uri 'self'; form-action 'none'
  ```

  It is the policy above with one addition, `'wasm-unsafe-eval'`, which
  permits compiling a WebAssembly module and nothing else (`eval` stays
  refused). `frame-ancestors` cannot be given in a document; a host that can
  set headers should send it, and `X-Content-Type-Options: nosniff`.
  The end-to-end suite of the static site runs under this policy and fails
  on any violation.

- **It can be kept by the browser.** The build writes a service worker
  (`sw.js`) that keeps the site's own files, so the site opens with no
  network. It answers only for requests to its own origin that it was built
  with a file for, fetches nothing from anywhere else, and keeps one cache,
  named after the build, which the next build's worker replaces. The page
  itself is asked of the network first, so a visitor who is online gets the
  published build.
- **It can be shown inside another page.** `?embed=1` leaves the bar out and
  says in one line what this is, and reaches no incident capture, by its
  address or otherwise. `&scenario=<id>` also starts an incident,
  and only here: on a server the simulation is shared, and there an address
  starts nothing. A host that can set headers and does not want the site
  framed should send `frame-ancestors`.

The site is static files. Publishing it shows the bundled, fictional
platform to whoever opens it and nothing else: there is no state on a server
to reach, because there is no server.

## Containers

- Server: distroless image, non-root user, read-only root filesystem, all
  capabilities dropped, `no-new-privileges`. The one directory it may write,
  `/data`, is empty in the image and used only when `AEGIS_DATABASE` names
  a file in it on a mounted volume.
- Web: unprivileged nginx, all capabilities dropped, `no-new-privileges`. It
  caps request bodies to the API at 32 KiB, and at 8 MiB on the routes
  that carry files (the workspace's, and saving a session by name), which it passes through without buffering them to disk.
- The API port is not published; it is reachable only through the web
  container. The web port binds to `127.0.0.1` by default.

## Supply chain

- Lockfiles are committed and CI installs with `--locked` /
  `--frozen-lockfile`.
- Dependencies come from crates.io and npm only.
- No secrets are needed to build, test or run; none are in the repository.
  `.env` files are git-ignored and `.env.example` contains no values.
- A release (`.github/workflows/release.yml`) is built from the commit CI
  tested, and only when the version in `Cargo.toml` has no tag yet. The two
  jobs that hold a token that can write run no third-party action:
  `actions/checkout`, then the runner's own `docker` and `gh`. One may write
  packages and the other the tag and the release; neither holds the other's
  permission, and no job triggered by a pull request holds either.
- The images are started together and the server is asked for its version
  before anything is pushed. A release lists each image's digest, so a
  deployment can name `image@sha256:…` instead of a tag that moves.

## Deploying beyond localhost

AEGIS has **no authentication**. It is a demonstration meant to run on a
developer machine or behind something that provides access control. Anyone who
can reach the API can start scenarios and reset the simulation, and on a
server with a database read and delete the sessions saved on it (they cannot
reach anything else through it). If you expose it, put it behind an
authenticating reverse proxy and set `AEGIS_ALLOWED_ORIGINS` to the exact
public origin.

## Reporting

Please open a GitHub issue for anything that looks wrong. There is no
production deployment and no user data, so public reports are fine.
