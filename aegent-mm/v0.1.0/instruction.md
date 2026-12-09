# aegent-mm v0.1.0 — instruction

Staged specification and runbook for the agent that builds and operates `aegent-mm`. The strategy itself is defined in [definition.md](definition.md). This file says how it is built, tested, run and changed.

## 1. Objective

```
wallet     the futures wallet whose USDC balance holds only aegent-mm funds, instance aegent-mm-00
V          liquidation value of the wallet in USDC, definition 5.8
V0         V at the first live start; 100 USDC on the first test
target     V ≥ V0 at every daily checkpoint, 00:00 UTC
loss cap   d = 0.20 on the first test: the guard closes everything when V < 80 USDC
```

- The design does not guarantee the target.
- The guard limits the loss. Gaps, fees and funding can carry the realized loss past the cap.

## 2. Roles and limits

| Actor | Does | Never does |
|---|---|---|
| agent | builds, tests, backtraces, prepares runs, reports; stays outside the order path | handles keys; starts a live run; commits, pushes or opens pull requests; changes account-wide settings; downloads data without a go-ahead |
| operator | holds the keys; approves `Θ`, software changes and model changes; starts and stops live runs; commits | — |
| program | runs the deterministic state machine of the definition | takes a decision the definition does not contain |

## 3. Venue and account

| Item | Value |
|---|---|
| venue | Binance USDⓈ-M futures, USDC-margined perpetual contracts |
| contract | SOLUSDC only |
| account | verified, futures enabled; funds in a dedicated sub-account (leverage cap 5x) or in the main account, where the USDC futures balance holds only these funds |
| modes | one-way position mode, cross margin, single-asset mode |
| leverage | the smallest setting under which the start preconditions of definition 5.4 hold |
| API key | trade-only, no withdrawal right, restricted to the public addresses of the hosts that run the program; set by the operator in files only the operator can open, which the container reads read-only |

## 4. Repositories

| Repository | Holds |
|---|---|
| `aegentism` | the definition, this instruction, the program: all strategy logic |
| `aetelier-sdk` | venue connectivity, neutral: futures market data, history converter, signed private client |
| `aetelier-tracer` | backtracing, neutral: judging of maker orders, the re-arming maker pair order source, price bars |
| `aetelier-sentinel` | monitoring, neutral: probes the program's status |

- A capability the platform lacks is added there as a neutral feature. It is not built here.

## 5. Prerequisites in the platform

| Id | Capability | Repository | Needed for |
|---|---|---|---|
| P1 | futures market data: order book, trades, best bid and ask, mark price and funding, contract rules | `aetelier-sdk` | collection |
| P2 | converter from Binance's public trade history to the collector's trades parquet | `aetelier-sdk` | long backtraces |
| P3 | signed private client: orders, cancels, user data stream, account, fees, brackets, dead-man switch, stop orders | `aetelier-sdk` | live runs, gates 3 and 4 |
| P4 | re-arming maker pair order source, with price bars in its output | `aetelier-tracer` | backtraces, gate 2 |

- Each is neutral work in its own repository, agreed with the operator before code is written.
- A stage that needs a missing capability waits for it.
- Live prices come from the private client's requests for the last price, the best bid and ask and the mark price, once per second.
- Account events that wait together are processed together, and the orders that follow them are sent nearest level first. Sent farthest first, an order placed late can trade before a nearer one exists; that ended two demo runs by failure on 2026-12-05.

## 6. Program

A Rust workspace in this repository.

| Part | Responsibility | Touches |
|---|---|---|
| core | `Θ`, `R`, binding checks, presets, `s0`, `Quote`, `Step`, `Value`, `Stop`, cells: exactly the definition | nothing |
| cells file | writes the orders file of definition 5.12 from `Θ` | a file |
| accounting | runs `Value` and `Stop` over tracer's fills and bars; produces the run ledger and the exit | tracer's output |
| sweep | builds candidates, calls tracer, collects reports | tracer |
| runner | live: reads the binding and the prices, verifies account and preconditions, runs `Init`, `Run` and `Closing`; renews the dead-man switch; keeps the backstop order; reconciles after a reconnection | the SDK |
| status and log | read-only JSON status; JSON-lines event log | HTTP, a file |

- One code path: live operation and replay accounting use the same core.
- No fill logic and no raw tape reading in this repository.
- Credentials come only from the environment and are redacted in every output.
- Fee rates are read at start and recorded. They never block a start.

## 7. Data

| Source | Use | Rule |
|---|---|---|
| Binance public history, SOLUSDC `aggTrades`, from 2024-01-04 | long backtraces | converted by P2; downloaded only after the operator's go-ahead |
| Binance public `fundingRate` files | funding in replay | same |
| own collection through P1: trades, best bid and ask, mark price | comparison of replay with live runs | starts when P1 works |

- In replay `b = a =` the last print.

## 8. Backtrace and choice of Θ

```
candidates   a small lattice: band β of the range preset, number of grids N, TP on or off
sizing       q = the largest lot whose range-bound loss stays within the loss budget V − V0·(1 − d)
replay       each candidate from many start dates:  cells file → tracer → accounting
split        candidates are chosen on one period and confirmed on a later one
report       per candidate, as distributions:
               share of runs with V ≥ V0 at every daily checkpoint
               median and 5th percentile of final Π_last
               share of runs ended by guard, by risk, by tp
decision     the operator approves one Θ, or none
```

- A backtrace measures the past. It promises nothing about a live run.

## 9. Gates before the first live run

| Gate | Passes when | Needs |
|---|---|---|
| 1 properties | invariants I1 to I4, cell properties C1 to C4 and the profit identity hold on generated tapes; the reference instance reproduces definition section 7 | the core |
| 2 parity | the replay of a real Binance SOLUSDC grid over its real period reproduces the app's matched pairs: same count, same levels; each difference explained | P4; the grid's history from the operator |
| 3 demo plumbing | on Binance's demo environment: start, a fill and its opposite order, stop by command, stop by guard, a backstop trade, expiry of the dead-man switch, reconnection with reconciliation | P3; demo keys set by the operator |
| 4 dry-run | on the real account of the run: binding read, account and preconditions verified, the order list equals `Quote(s0)`, nothing sent | P3; keys set by the operator |

- Gates 2 and 3 also settle the assumptions of definition section 9 that they can observe: the opposite order on a partial fill, fee rates, stop-order mechanics, the behaviour of the dead-man switch.
- A failed gate stops the sequence. The fix follows the change classes of section 12.

## 10. Live run

| Step | Who | What |
|---|---|---|
| prepare | agent | the approved `Θ` and `R`; the dry-run output of gate 4 for them |
| start | operator | the start command on the host, carrying `Θ` and `R` |
| run | program | definition sections 5 and 6 |
| stop | operator, or an exit of the definition | `Command(stop, keep)`, or the exit's own closing |
| after | — | nothing restarts by itself |

| Command | Effect |
|---|---|
| `aegent-mm check <settings>` | reads the contract rules, the account and the prices and prints the plan: `Θ`, `R`, the binding, the start orders, the backstop triggers and the account findings; writes the result to `check.json` in the run directory; sends nothing |
| `aegent-mm run <settings>` | starts a run on the venue's demo environment |
| `aegent-mm run <settings> --live` | starts a run on the production venue |
| `aegent-mm close <settings>` | after a program that ended without closing: cancels every order and conditional order on the symbol, closes the position with a reduce-only market order and verifies both; `--live` is required on the production venue |

- The settings file carries `Θ` as a range preset or as bounds, `R`, the program values and where the key is read from: the names of environment variables (`api_key_env`, `hmac_secret_env` or `ed25519_key_env`) or the paths of files only their owner can open (`api_key_file`, `hmac_secret_file`). The settings file never holds a key: a field that holds one is refused and not repeated. `aegent-mm/runner/settings.example.toml` shows every field.
- An interrupt or terminate signal is `Command(stop, keep)`; `keep` follows `on_signal` in the settings.
- After an exit by `guard` the file `guard-tripped.json` is written beside the status file. No run starts while it exists; removing it is the operator's reset.
- Host: the container of `aegent-mm/container/`, on the development machine or on a cloud instance. The development machine also builds, tests and backtraces. Gate 4 runs as `check` in the container, on the host of the run.
- The agent prepares host commands as single commands. The operator runs them.
- Exchange-side protections follow definition 6.1. `T_dead`, `T_data` and `T_stream` are set with `Θ` and shown in the dry-run.

| Container part | Content |
|---|---|
| image | `Dockerfile`: the runner built with Rust 1.99.0, the toolchain of `rust-toolchain.toml`, on a distroless runtime; both base images pinned by digest; `.dockerignore` lets only the manifests and the sources into the build |
| operator file | `.env` beside `compose.yaml`, made from `.env.example`: the user id, the settings file, the run directory, the two key files, the status port; never committed |
| settings | mounted read-only at `/etc/aegent-mm/settings.toml`; key files at `/run/secrets/aegent_mm_api_key` and `/run/secrets/aegent_mm_hmac_secret`; `directory = "/var/lib/aegent-mm"`; `listen = "0.0.0.0:8790"`; `settings.example.toml` there shows them |
| user | `AEGENT_MM_USER`: the uid:gid that owns the key files, which stay mode 600 |
| restart | none: a program that ends stays ended |
| stop | `docker compose stop` sends the terminate signal and waits 120 s for the closing before it kills the program |
| status | published on `127.0.0.1` only, at `AEGENT_MM_STATUS_PORT` |
| log | the program's output, at most five files of 10 MB |

| Step | Command, in `aegent-mm/container/` |
|---|---|
| build | `AEGENT_MM_REVISION=$(git rev-parse HEAD) docker compose build check` |
| dry-run | `docker compose run --rm check` |
| start | `docker compose --profile live up -d live` |
| status | `curl -s http://127.0.0.1:8790` |
| log | `docker compose logs -f live` |
| stop | `docker compose stop live` |
| close after a program that ended without closing | `docker compose run --rm close` |

- The demo environment uses its own operator file, `demo.env`, with a demo settings file, the demo keys, its own `AEGENT_MM_PROJECT` and its own status port: the same commands with `--env-file demo.env`, the service `demo` in place of `live`, and `docker compose --env-file demo.env run --rm demo close /etc/aegent-mm/settings.toml` to close.
- On the development machine a run lasts only while the machine is awake: asleep, the program stops renewing the dead-man switch and the venue cancels its orders (derived from the crash test of 2026-12-05 on the demo environment).
- A cloud instance needs Docker Engine with the compose plugin, a clone of this repository at the commit to run, and its own operator file.
- The API key's address restriction holds the public IPv4 address of every host of a run. The futures API hosts publish no IPv6 address (measured 2026-12-05).
- Binance refuses API requests from restricted locations (reported). `check` on the instance shows whether its location is served, before any start.
- An instance with the development machine's architecture can load the image instead of building it: `docker save aegent-mm:local | ssh <host> docker load`.

By-hand procedure when the host is unreachable, by the operator, in the Binance app, on the account of the run:

1. Cancel all open orders on SOLUSDC, stop orders included.
2. Close the SOLUSDC position at market.
3. Check that no open order and no position remain.

## 11. Monitoring

| Status field | Content |
|---|---|
| `state` | `idle`, `init`, `run`, `closing`, `ended` or `attention` |
| `reason` | exit reason of the last run |
| `h`, `pos` | empty level, position |
| `pi_last`, `v`, `v0`, `floor` | `Π_last`, `V`, `V0`, `V0·(1 − d)` |
| `rho` | risk ratio |
| `orders_resting`, `orders_expected` | resting orders, size of `Quote(s)` |
| `backstop` | trigger of the resting backstop order, or none |
| `age_data_ms`, `age_stream_ms`, `age_deadman_ms` | time since the last price, the last user-stream message, the last dead-man renewal |
| `checkpoint` | result of the last daily checkpoint |

| `attention` when |
|---|
| `V` is within a set distance of the floor |
| the resting orders differ from `Quote(s)` |
| a position is open without its backstop order |
| a run ended by `guard`, `backstop`, `failure` or `risk` |

- The status is served read-only and published on the host's loopback address only. `aetelier-sentinel` probes it through a private network to the host, with an `http` target judged on a JSON field.
- The event log holds one JSON line per fill, per exit and per daily checkpoint.

## 12. Reviews and changes

A review is made when the operator asks for one.

| Part of a review | Content |
|---|---|
| parity | live ledger against tracer's replay of the same days: fills, prices, fees; each difference classified |
| result | the run's outcome placed in the backtrace distribution of its `Θ` |
| incidents | exits by `guard`, `backstop`, `failure` or `risk`; attention states; invariant breaks |
| proposals | a few at most, each with evidence, expected effect and risk; "no change" is a valid outcome |

| Change class | What changes | Evidence | Approval |
|---|---|---|---|
| parameters | `Θ` of the next run | a sweep report of section 8 | the operator approves one `Θ` per run, then starts it |
| software | code here or in a platform repository | the change in the working tree; the gates it touches re-run | the operator reviews and commits |
| model | the definition | a measured reason from live runs or backtraces | the operator approves the amendment of `definition.md` first; software follows |

- Reviews and proposals are written outside this repository, at a place named by the operator.
- Nothing reaches live funds without the operator's approval.

## 13. Records

| Record | Content |
|---|---|
| run record | `Θ`, `R`, the binding as read, fee rates, start and end time, exit reason |
| backtrace record | sha256 of the cells file and of each tape, tracer trace id, tracer version, definition version |
| event log | fills, exits, daily checkpoints |

- This version makes no attestation. The records are kept so that one can be added later.
