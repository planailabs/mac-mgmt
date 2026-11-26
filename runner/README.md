# mac-mgmt-runner

Orchestrator daemon that spins up a matrix of mac-mgmt test clusters on a
remote Incus host, reconciles their configurations against a mac-mgmt
server, monitors heartbeats, and periodically re-provisions random cells.

Runs as a long-lived daemon with a local HTTP API. The same binary
exposes CLI subcommands that drive the daemon over that API.

## What it does

For each configured cell of the `(agent provider) × (LLM provider) ×
(cloud provider)` matrix the runner:

1. Creates a cluster on the mac-mgmt server (scoped to one organization).
2. Uploads the matching `ClusterConfig` via the setting API.
3. Generates a fresh Ed25519 host key and derives the expected
   `instance_id` (hex SHA-256 of the SSH-wire public key) before any VM
   boots.
4. Fetches a ready-to-use cloud-init YAML from the server, embedding
   that host key so the daemon reports the predicted `instance_id`.
5. Launches an Incus container/VM with the cloud-init as `user-data`.
6. Watches for a heartbeat with the expected `instance_id`. If none
   arrives within `deploy_timeout` (default 15 minutes) the instance is
   torn down and recreated with a new host key; the cell retries
   indefinitely. Each timeout is reported to Sentry and the
   `deploy_failures` counter visible in `status` keeps climbing so the
   operator can see repeat offenders.
7. Every `vm_chaos_interval` (default 30 minutes), picks a random
   running cell and either toggles a random instance's power state
   (running→stop or stopped→start based on live Incus status) or
   fully reprovisions the cell — exercising restart, recovery, and
   bootstrap paths continuously. (Legacy config key
   `random_reprovision_interval` still accepted.)

Failures are logged to Sentry with the matrix cell key and attempt
count as tags.

Ollama cells default to `smollm2:1.7b` — small enough to keep the test
instances cheap, large enough to support tool calling.

## Setup

1. **mac-mgmt server** must be reachable at its **REST API URL** —
   `api.external_url` in the server config (default port 7378),
   **not** the web UI port (default 7377, OIDC-protected). The runner
   runs a preflight `GET /api/self` at startup and refuses to proceed
   if the URL redirects to an OIDC sign-in page.
2. **Admin token**: created directly in the DB or via the web UI
   (`kind = "admin"`).
3. **Pick an organization** — every matrix cluster will be created
   inside it so an existing org-scoped setting token can manage them.
4. **Incus host** with the HTTPS listener enabled and a client cert
   trusted:

   ```
   # on the Incus host
   incus config set core.https_address :8443
   incus config trust add-certificate /path/to/runner-client.crt
   ```

5. **Runner config**: copy `config.example.toml` to
   `/etc/mac-mgmt-runner/config.toml` and fill in:
   - `mgmt.url`, `mgmt.admin_token`, `mgmt.organization_id`
   - `incus.url`, `incus.client_cert`, `incus.client_key`
   - `matrix.cloud_api_keys` for each cloud provider you want included
   - optional `sentry.dsn`

## CLI

```
mac-mgmt-runner [--config PATH] <command>

daemon                 Run the orchestrator + HTTP API
status [--json]        Fleet snapshot (dials the running daemon)
provision              Force a reconcile (ensure every cell is present)
teardown --yes         Destroy every provisioned cell
reprovision [KEY]      Destroy+recreate one cell (KEY omitted = random)
matrix [--json]        Print the computed matrix without touching anything
```

Subcommands other than `daemon` and `matrix` are thin HTTP clients that
dial `http://{api.bind}:{api.port}` — default `127.0.0.1:9400` — and send the
API token from the config they were started with (`[api] token`, or
`RUNNER_API_TOKEN` when the config has none).

### Status output

```
matrix: 8 cells, 5 running
  ✔ running openclaw-ollama             cluster=... incus=mmr-openclaw-ollama
  ✔ running openclaw-cloud-anthropic    cluster=... incus=mmr-openclaw-cloud-anthropic
  … launching openclaw-cloud-openai     cluster=... incus=mmr-openclaw-cloud-openai
  ✗ running none-ollama                 cluster=... incus=mmr-none-ollama  fail=1  [mgmt error: ...]
```

- `✔` — healthy heartbeat within `heartbeat_stale_after`
- ` ` — healthy but no explicit probe data
- `…` — still launching (no matching heartbeat yet)
- `✗` — unhealthy (stale heartbeat or a failing service probe)
- `·` — not provisioned

Cells that time out in `launching` are torn down and retried forever;
the `fail=N` counter in the row keeps climbing so repeat offenders are
visible.

## HTTP API

```
GET  /                       # self-contained HTML dashboard
GET  /status                 # JSON snapshot
POST /provision
POST /teardown
POST /redeploy
POST /gc
POST /chaos
POST /reprovision            # random
POST /reprovision/<key>      # specific cell
POST /shutdown
```

`GET /` serves a small single-page dashboard with the fleet summary,
a per-cell table (stage, node count, cluster id, instance names/ids,
heartbeat freshness + probe summary, deploy-failure counter) and
action buttons that POST to the JSON endpoints. Auto-refreshes every
5 seconds.

Every route — `/status` and `/` included — requires the `[api] token`
(or `RUNNER_API_TOKEN`) as `Authorization: Bearer <token>`; with no token
configured the API answers 401 to everything. The page renders the same
authenticated data as `/status`, so a browser signs in once at
`http://127.0.0.1:9400/login` with that token (a form post, so the token
never rides in a URL or the request log). The login leaves an `HttpOnly`,
`SameSite=Strict` cookie that the page's 5 s reload and its action buttons
then carry.

## Cloud-init endpoint (server side)

`POST /api/setting/cloud-init` is not specific to the runner — it's
usable in production whenever a fresh machine needs to bootstrap into a
cluster. The body is:

```json
{
  "system": "x86_64-linux",
  "server_url": "https://mgmt.example.com",   // optional
  "daemon_version": "0.1.5",                   // optional
  "label": "prod-bootstrap-2026-04-15",        // optional
  "host_key_pem": "-----BEGIN ...",            // optional
  "instance_id": "abc123..."                   // optional, echoed back
}
```

The response is `{cloud_init, sync_token, instance_id}`. Pipe
`cloud_init` directly into any cloud provider's user-data field.

On the server's own host the same bootstrap is available without a token,
for provisioners that can run commands there (plan-ai-cloud's node
containers do this over Incus exec). Each prints JSON; `DATABASE_URL`, if
set, is used instead of the config file's database:

```
mac-mgmt-server cloud-init --cluster <id> --server-url <url> [--host-key-file <pem>] [--label <s>]
mac-mgmt-server clusters
mac-mgmt-server machines --cluster <id>
mac-mgmt-server forget-machine --cluster <id> --instance-id <id>
```
