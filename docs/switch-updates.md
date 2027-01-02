# Switch updates

The Switch build (an NRO started from hbmenu) updates itself from GitHub releases of
[`JohnUzoka/horizon-nx`](https://github.com/JohnUzoka/horizon-nx/releases), following the release
updater protocol of Skate 3's Rust engine, with versions where Skate 3 has build numbers
(`release.json` schema 2). The code is `crates/horizon-client/src/switch_update.rs`. Other
platforms don't use it; they have the launcher.

## What the player sees

1. The title's version line, bottom left, names the release: `Horizon 26.3 (Rust), Switch 0.1.0`,
   or `Switch dev build` for a build that isn't a release.
2. With the first title screen of a launch, a background thread asks GitHub's API for the
   repository's releases. Without a connection the check fails quietly. Only the log records it.
3. If there's a newer Switch release, a toast says so, and the title's Realms button (disabled on
   the Switch) becomes **Update to 0.1.1** (the version on offer).
4. Pressing it asks first: **Update Horizon?**, with the download's size and a note that worlds
   and settings stay, and **Update** or **Cancel**.
5. **Update** downloads the release's `horizon.nro` next to the running one as
   `horizon.nro.download`, with the percentage on the button. The download is checked, then the
   running NRO is renamed to `horizon.nro.old` and the new one takes its name. A toast says the
   version is installed.
6. The button becomes **Quit to finish the update**. When the game exits through the homebrew
   loader, the loader starts the new NRO right away (`envSetNextLoad`). When the exit goes through
   AM to HOME instead, start Horizon again from hbmenu. That happens when heap pages are still held,
   for example by an open socket (`horizon-nx` `release_horizon_services`); so far that is the usual case.
7. The new version's first launch shows **Horizon updated: Now on 0.1.1**. A
   `horizon.nro.updated` marker, left by the install and removed as it's read, tells it so. The old
   NRO, if started instead, doesn't claim it.
8. If anything fails, a toast gives the reason, the log has the details, and the button changes to
   **Retry the update**, which retries without asking again.

The game files prepared next to the NRO (`.local/`, `saves/`, `options.txt`) are never touched.
An update replaces only the NRO.

**Rolling back:** delete `horizon.nro` and rename `horizon.nro.old` to `horizon.nro`. Only one
older NRO is kept.

## The protocol

- **Source.** Releases come only from `https://api.github.com/repos/JohnUzoka/horizon-nx/releases`,
  read 100 per page. A page with fewer than 100 releases is the last. A list longer than 10 pages
  is an error rather than a partial answer.
- **Versions.** `major.minor.patch`: three whole numbers, each written without leading zeros,
  nothing after them (no `-rc1`). They compare part by part, so 0.10.0 is above 0.9.0. 0.0.0 is
  the development build's and never a release.
- **Which releases count.** Each release must meet all of these:
  - It is published: not a draft, not a pre-release, and it has `published_at`.
  - It is tagged `v<version>`, as `v0.1.0`.
  - It has three assets, all in the `uploaded` state: `horizon.nro`, `horizon.nro.sha256` and
    `release.json`.
  - Each asset's `browser_download_url` is exactly
    `https://github.com/JohnUzoka/horizon-nx/releases/download/<tag>/<name>`.
- **Which release wins.** The highest version above the running one, provided its `release.json`
  checks out. If it doesn't, the next highest is tried.
- **`release.json`** must match its release exactly:
  `{"schema":2,"target":"switch","repository":"JohnUzoka/horizon-nx","version":"0.1.0","tag":"v0.1.0","revision":"<40 lowercase hex digits>"}`.
  The revision is the commit the NRO was built from.
- **`horizon.nro.sha256`** is `sha256sum`'s line: 64 hex digits, then `horizon.nro`.
- **Download.** The NRO must:
  - match that SHA-256;
  - match GitHub's own `digest` of the asset (`sha256:<hex>`), when the API gives one;
  - be at most 256 MiB;
  - have `NRO0` at offset 0x10.
- **Transport.**
  - HTTPS only, redirects included (`ureq` with `https_only`; asset downloads redirect to
    `release-assets.githubusercontent.com`).
  - Connect timeout 15 s, read timeout 30 s.
  - No token is ever sent. GitHub's unauthenticated limit is 60 API requests an hour per address,
    and a check makes one or two.

A build knows its version from `HORIZON_SWITCH_VERSION` at compile time. A development build has
none and counts as 0.0.0, so any release updates it.

## Making a release

The release is built from a committed release branch, with these steps. The helper that once automated
them lives in the maintainer's own tooling and is not part of this repository.

1. Build the NRO with `HORIZON_SWITCH_VERSION=VERSION`, `HX_NACP_VERSION=VERSION` and
   `HORIZON_MSA_CLIENT_ID=cd57787f-9fe5-48bb-ab48-3613874ccfc0` set (this fork's public app ID for
   Microsoft sign-in; `build.sh` refuses a release without one), for example
   `sh packaging/switch/build.sh deko3d /path/to/out/horizon.nro`. The release commit must be checked
   out and pushed.
2. Write `horizon.nro.sha256` (`sha256sum horizon.nro`) and `release.json` with `schema` 2, `target`
   `switch`, `repository`, `version`, `tag` and the built commit's full revision.
3. Pack `horizon-switch-VERSION.zip` with `switch/horizon/horizon.nro` and the `switch/horizon/client.txt`
   that makes the NRO start the game. Without it the NRO runs a dedicated server.
4. Tag the built commit `vVERSION` and push the tag. The tag stays on that commit, which is
   `release.json`'s revision, even when the branch moves on.

Write the release notes (`RELEASE-NOTES.md`), then publish the four files as a GitHub release on the
existing tag `vVERSION`, not as a pre-release:

`gh release create vVERSION --verify-tag --notes-file RELEASE-NOTES.md horizon.nro horizon.nro.sha256 release.json horizon-switch-VERSION.zip`

Attach the PC preparer too (`horizon-prepare-<minecraft>-<platform>`: Windows x64, Linux x64, macOS
arm64 and x64), and point new installs at it: upstream's latest preparer may make files for a newer
Minecraft version than the Switch build reads. Cross-compile `horizon-prepare` for the four
targets with `cargo zigbuild`, make an exporter bundle with `horizon-prepare compile-exporters`
(JDK 25, so players need only their launcher's Java), then:

`sh packaging/switch/preparer/kits.sh TARGET_DIR EXPORTERS OUT`

Each kit holds the program, the sources it reads, the bundle, and the script players run
(`Prepare.bat`, `Prepare.command`, `prepare.sh`). The scripts name the server jar of the pinned
version: update that URL with `research-lock.json`. Extra assets don't affect the updater.



A development build counts as 0.0.0, so the first release can already be tested: a Switch running a
development build offers it, installs it, and its next launch says it was updated and names the
version on the title.
