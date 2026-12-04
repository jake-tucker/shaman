# Release signing

How Shaman's releases are signed, how the signing keys are kept, and what to do to rotate them, to recover from
losing one, and when one leaks. ADR-0098 records the decisions; this is the procedure.

## What signs a release

Every stable release carries three documents beside its archives:

- `manifest.json` names every archive an updater may install, by filename, SHA-256 and size.
- `release-notes.json` holds the notes of the last 20 stable releases. The manifest pins it by digest and size.
- `manifest.json.sig` holds one or more Ed25519 signatures over `b"shaman-release-manifest-v1\n"` followed by the
  manifest's exact bytes. Each signature names its key by `key_id`, the first 16 lowercase hex characters of the
  SHA-256 of the raw 32-byte public key.

An installed Shaman trusts the public keys compiled into it: `EMBEDDED_PUBLIC_KEYS` in
`crates/shaman-release-manifest/src/keys.rs`. It checks a signature by one of them **before** it parses the manifest,
and it accepts the manifest if at least one such signature verifies. While that table is empty, every build refuses
every update.

The release workflow signs from a GitHub environment named `release`. Only `main` can deploy to it, and only
`.github/workflows/manifest.yml` uses it, so no other workflow or branch sees the key. The signing step,
`cargo run -p shaman-release-manifest -- sign`, refuses any configured key that the key table lacks at the commit
being released. After signing, it verifies its own output the way a client does. A key the table lacks therefore
fails the release instead of shipping a release no build trusts.

## The keys

| Key | Where it lives | What it does |
| --- | --- | --- |
| `primary` | The `release` environment's secret `SHAMAN_RELEASE_SIGNING_KEY_PKCS8_B64`, plus an optional recovery copy in the password manager | Signs every release |
| `backup` | The password manager only. Never uploaded while `primary` is healthy | Takes over if `primary` is lost or leaks |
| `next` | The `release` environment's secret `SHAMAN_RELEASE_SIGNING_KEY_NEXT_PKCS8_B64`, plus a recovery copy in the password manager | Signs beside `primary` during a rotation's overlap |

### Offline backup posture

- Keep each key as one password-manager item named `Shaman release signing key: <role> (<key_id>)`. The item holds
  the base64 PKCS#8 v2 document as its password and the `key_id` in its notes. The `key_id` is how you match an item
  to an entry in `keys.rs`. It is not secret.
- A private key never goes into a file on disk, a `.env`, a git-tracked file, an issue or a chat.
  `scripts/release-signing-wizard.sh` keeps keys in shell variables and in a `0600` scratch directory that it deletes
  when it exits. It hands keys to you through the clipboard and clears the clipboard afterwards. If a clipboard
  manager keeps a history, delete the entry there as well.
- GitHub secrets are write-only. Once a key is uploaded, the password-manager copy is the only copy you can read.
- To check a key without exposing it, pipe it into `cargo run -p shaman-release-manifest -- inspect-key`. It prints
  the key's `key_id`, its public key and its `keys.rs` entry, and never prints the private key.

## First setup

1. Run `scripts/release-signing-wizard.sh` on macOS, Linux, or Windows in Git Bash. It first creates the `release`
   environment and checks that only `main` may deploy to it, with no reviewers or wait. It uploads no key until that
   check passes. Then it generates `primary` and `backup` and hands `backup` (and, if you choose, a recovery copy of
   `primary`) to your password manager. Finally it uploads `primary` and prints both keys' `keys.rs` entries.
2. Paste the entries into `EMBEDDED_PUBLIC_KEYS` as `[primary, backup]`. Commit the change and merge it to `main`.
   The wizard does not touch git.
3. Cut a release. Its draft is signed by `primary`. Every build from that release onward trusts both keys.

First setup is the one time a key is uploaded before the table holds it. Until step 2 is merged, `sign` refuses
`primary`, so no release can be signed in between.

Re-running the wizard is safe. It checks the environment again and lists which signing secrets are set. Then it
offers to keep them, replace the primary key, generate or set or delete the next key, generate a new backup key, or
print the table entry of a key you paste.

### Lost printout

The wizard prints every table entry twice: in its last stage, and again below its closing summary. If you lose
both, re-run the wizard and choose *Print the key table entry of a key you paste*. Paste each key from the password
manager to print its entry again. If `primary` has no recovery copy and no release has been signed with it yet,
choose *Generate a new primary key* instead, and commit the new key's entry.

## (a) Planned rotation

Rotate `primary` about every 90 days. The new key signs beside the old one for an overlap of about 90 days, which
covers at least two or three stable releases.

1. **Generate `K_new`.** Run the wizard and choose *Generate a new next key*. The wizard hands `K_new` to your
   password manager and prints its entry. It does not upload `K_new` yet.
2. **Commit `[K_old, K_new, backup]`.** Add `K_new`'s entry to `EMBEDDED_PUBLIC_KEYS`, keep `K_old` and `backup`, and
   merge to `main`.
3. **Set `_NEXT_`.** Run the wizard again, choose *Set the next key to one you paste*, and paste `K_new` from the
   password manager. It becomes `SHAMAN_RELEASE_SIGNING_KEY_NEXT_PKCS8_B64`. The wizard checks that the checked-out
   `keys.rs` holds `K_new`, and asks before uploading a key it lacks. `sign` refuses a key that the table at the
   release's commit lacks, so setting `_NEXT_` before step 2 is merged would make every release fail to sign until it
   is. That would be safe, but needless.
4. **Dual-sign through the overlap.** Every release now carries signatures by `K_old` and `K_new`. Call the first
   release that embeds `K_new` `vA`. Installs older than `vA` trust `K_old`, and `vA` and later trust both. Keep
   dual-signing until most installs have updated past `vA`: at least two or three stable releases, about 90 days.
5. **Promote `K_new`.** Run the wizard and choose *Replace the primary key*. Paste `K_new` from the password manager,
   then let the wizard delete `SHAMAN_RELEASE_SIGNING_KEY_NEXT_PKCS8_B64`. `sign` refuses one key configured twice,
   so `K_new` must not stay as the next key too.
6. **Retire `K_old`.** Drop `K_old` from `EMBEDDED_PUBLIC_KEYS`, which leaves `[K_new, backup]`, and merge to
   `main`. Delete `K_old`'s recovery copy from the password manager.

> **Verify-before-parse and ancient installs.** A client checks signatures before it reads anything in the manifest.
> Once `K_old` stops signing, an install older than `vA` trusts no key that signs new releases. It fails closed at
> signature verification and never reads `minimum_updater_version`, so it cannot even be told to upgrade by hand.
> Such an install stops seeing updates and must be upgraded manually: by re-running `install.sh` or `install.ps1`,
> or by downloading from GitHub Releases. This is why the overlap spans several releases. Mention it in the release
> notes of the release that drops `K_old`.

## (b) Emergency failover

First decide which case you are in.

- **Loss:** the key is gone but nobody else has it. For example, the secret was deleted, or the repository was moved
  and its environments were lost.
- **Compromise:** someone else may have the key. For example, it was printed in a CI log, committed, pasted
  somewhere, or the password manager was breached.

If in doubt, treat it as a compromise.

### Loss of `primary`

1. Run the wizard, choose *Replace the primary key*, and paste `primary` from its recovery copy in the password
   manager. The public key, the `key_id` and `keys.rs` all stay the same.
2. If there is no recovery copy, fail over to `backup` instead. Follow the compromise steps below, without the
   urgency. The lost key cannot sign, but it cannot be recovered either.

Losing `backup` (the password-manager item) while `primary` is healthy is not urgent. Generate a new backup with the
wizard's *Generate a new offline backup key*, add its entry to `keys.rs`, and keep the old `backup` in the table
until releases embedding the new backup are widely installed.

### Compromise of `primary`

The attacker can sign manifests that every current install trusts. To use them, the attacker would still need to
publish a release on the repository, because clients only fetch from `github.com/jake-tucker/shaman/releases`.
Rotate any GitHub credential that might also be exposed, and then:

1. **Stop signing with the leaked key.** Run the wizard, choose *Replace the primary key*, and paste `backup`. From
   now on, releases are signed by `backup`, which every install already trusts.
2. **Generate `primary_2` and `backup_2`.** In the same wizard run, choose *Generate a new next key* (`primary_2`)
   and *Generate a new offline backup key* (`backup_2`). Both go to the password manager only.
3. **Commit `[backup, primary_2, backup_2]`.** Drop the compromised `primary` from `EMBEDDED_PUBLIC_KEYS` and merge
   to `main`.
4. **Set `_NEXT_` to `primary_2`.** Re-run the wizard, choose *Set the next key to one you paste*, and paste
   `primary_2`. The spec lists this step before the commit. The order makes no difference to safety: before the
   commit lands, `sign` refuses `primary_2` and no release is signed at all.
5. **Publish an emergency release, `vE`, at once.** It is dual-signed by `backup` and `primary_2`. Once `vE` is
   published, `/releases/latest` points past every release the leaked key could have signed, and installs that
   update to `vE` stop trusting the leaked key.
6. **Dual-sign through the normal overlap.** Keep `backup` as primary and `primary_2` as next for about 90 days, or
   two or three stable releases.
7. **Promote `primary_2` and retire `backup`.** Run the wizard, choose *Replace the primary key*, paste `primary_2`,
   and delete the next key. Drop `backup` from `EMBEDDED_PUBLIC_KEYS`, which leaves `[primary_2, backup_2]`, and
   delete the old `backup` item. `backup_2` is the offline backup from now on.

Installs older than `vE` stop trusting new releases once `backup` stops signing in step 7, as in a planned rotation.
They upgrade manually.

## (c) Pre-publish checklist

A published release is immutable. Check every signed draft before you click Publish.

1. **Verify the draft:**

   ```sh
   cargo run -p shaman-release-manifest -- verify-draft vX.Y.Z
   ```

   It needs `gh` logged in as someone who can see drafts. It downloads the draft's assets into a temporary directory
   and checks the following:

   - The draft has all ten archives (five bare, five desktop), `manifest.json`, `manifest.json.sig` and
     `release-notes.json`.
   - The manifest verifies against `EMBEDDED_PUBLIC_KEYS` exactly as a client verifies it, and names all ten
     archives. A manifest assembled with `--allow-partial-desktop` names fewer, so it is never ready to publish.
   - Every archive and `release-notes.json` matches its pinned SHA-256 and size.
   - `gh attestation verify` traces `manifest.json`, `manifest.json.sig`, `release-notes.json` and the macOS desktop
     `.zip` to the workflow run that built them.

   If anything fails, fix the draft and re-run its workflow. Do not publish it.
2. **Before the first signed release only, do a live client dry run over local HTTP.** Build a client that can be
   pointed at a mock release server instead of GitHub:

   ```sh
   SHAMAN_APPLE_TEAM_ID=<team id> cargo build --release --features updater-test-override
   ```

   Serve the draft's downloaded assets from a local HTTP server and point that build at it with
   `SHAMAN_TEST_UPDATE_CONFIG`. Confirm that it discovers the release, verifies the signed manifest, downloads and
   digest-checks the archive, checks the notarized `.zip`'s Developer ID and Team ID on macOS, and stages the update.
   `docs/validation/0996-auto-update.md` records each platform's result. Do this again whenever signing, key rotation
   or packaging changes.
3. **Publish.**

## Reference

| Command | What it does |
| --- | --- |
| `scripts/release-signing-wizard.sh` | Sets up the `release` environment and its keys; re-run it to rotate or replace keys |
| `cargo run -p shaman-release-manifest -- keygen [--role <role>]` | Generates a key and prints it with its `key_id` and `keys.rs` entry |
| `cargo run -p shaman-release-manifest -- inspect-key [--role <role>] < key` | Prints a key's `key_id` and `keys.rs` entry |
| `cargo run -p shaman-release-manifest -- assemble --tag <tag> --assets-dir <dir> --out-dir <dir> [--allow-partial-desktop]` | Writes `manifest.json` and `release-notes.json` from a draft's archives |
| `cargo run -p shaman-release-manifest -- sign --manifest <path> --out <sig-path>` | Signs with the configured keys and verifies the result |
| `cargo run -p shaman-release-manifest -- verify --manifest <path> --sig <path> [--assets-dir <dir>] [--running-version <version>]` | Verifies as a client does, plus every file's digest; holds the release to a running build's version only when given one |
| `cargo run -p shaman-release-manifest -- verify-draft <tag>` | Runs the pre-publish check of a draft release |
