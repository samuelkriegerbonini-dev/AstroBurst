# Keep the v1 REST routes as legacy and put new server work in v2

The headless server (`astroburst-server`, the `server` feature) serves two API generations from one process, both contributed by Jae-Joon Lee. The v1 routes have no version prefix (`/sessions`, `fits/open` and `fits/header` by slot, the `image/render`, `image/stf` and `image/viewport` renders, and three background jobs: `stacking/stack`, `stacking/drizzle` and `pipeline/run`, with status, cancel and a server-sent event stream). The v2 routes live under `/v2` and add image references with HDU and ASDF-array selection, inspection, coordinate transforms, cutouts, binning, statistics, histograms and a render that takes the desktop display settings. Both generations share the sessions and the per-session image cache.

The 1.0 review of 2026-11-25 (findings SERVER-02, SERVER-05, SERVER-06 and SERVER-07) asked for the server's stacking to match the desktop (the per channel memory check, the X-Trans refusal, the frames left out with the reason and every warning) and for `/v2/stats` to treat exact zeros as the desktop does, which kept every zero until then. Changing the v1 routes in place would change the results of clients that already call them. The owner decided on 2026-11-25 to leave v1 as it is and move the work to v2 (D-SERVER-V2 in the review decisions). The decision shipped in 0.9.2 (2026-11-30).

## Decision

- The v1 routes are legacy. They keep answering with their current behaviour, including the 0.05 to 20 clamp of the dark scale of the v1 pipeline (`server/handlers/pipeline.rs`), and they get security fixes only: the guard of `server/science/access/guard.rs` (token, `Host` and `Origin` checks, path roots) runs in front of every route, v1 included. No new behaviour goes into them.
- New server behaviour goes into v2. Stack, drizzle and pipeline have v2 routes (`POST /v2/sessions/:sid/stack/jobs`, `/drizzle/jobs` and `/pipeline/jobs`) that call the same entry points as the desktop commands through one service shared by both, `service/stacking`. The desktop commands in `cmd/stacking/integration` and the v2 routes in `server/science/endpoints/stacking.rs` call the same functions, so defaults, memory checks and refusals cannot drift apart. A v2 job records an outcome (`GET /v2/sessions/:sid/jobs/:jid/outcome`) with the number of frames combined, the frames left out with the reason, every engine warning, the products and the header cards of the product.
- The three v1 job routes (`GET` and `DELETE /sessions/:sid/jobs/:jid`, `GET .../stream`) have v2 aliases under `/v2/sessions/:sid/jobs/:jid` with the same handlers, so one client can follow jobs of either generation.
- `/v2/stats` follows the desktop rule for exact zeros and takes `zero_rule` to force it; v1 has no statistics route.
- `docs/server-api.md` is the reference for both generations and says that v1 is legacy. A test, `server/api_docs/route_docs.rs`, fails when that file and the routers (`server/app/router.rs` and the merged `server/science/routing/routes.rs`) disagree.

## Consequences

- Existing v1 clients keep working without change, and a v1 slot stays readable by every v2 route that takes a `ref`.
- The v1 stack and drizzle routes still do not read DQ, ERR or weight planes, and the v1 pipeline keeps its dark scale clamp; a client that needs the desktop's behaviour moves to the v2 job routes.
- The v2 stacking routes write no PNG preview (`png_path` is `null`); `/v2/sessions/:sid/render` draws the product.
- `POST /sessions/:sid/image/stf` and `POST /sessions/:sid/image/viewport` have no v2 equivalent yet, so those two v1 routes remain the only way to get their output.
- A fix in a v1 handler is limited to security. A behaviour bug found in a v1 route is answered by its v2 route, not by changing v1.
- The files contributed by Jae-Joon Lee keep his attribution; new logic goes into the owner's modules (`server/science`, `service`, `core`, `infra`) and is called from his files.

## Alternatives considered

- Change the v1 stack, drizzle and pipeline routes to the desktop's behaviour in place: one route set to keep, but existing clients would get different results and new refusals from the same request without any change of path. Rejected.
- Remove the v1 routes: breaks every existing client and the contributor's original guide (`src-tauri/SERVER.md`). Rejected while the server is pre-1.0 and used.
- Give v2 its own copy of the stacking defaults: faster to write, but the desktop and the server would drift. Rejected in favour of the shared service.
