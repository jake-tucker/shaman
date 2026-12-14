# Desktop app walks

Hands-on checks for the Shaman desktop app, kept beside the list to read again whenever a provider's pin moves (from jake-tucker/shaman#824, Part 4). On Windows, an agent's session carries out what is an observation and a person carries out what is a judgement.

## The long walk

Run once before the first release, on a Mac and on Windows.

1. **First launch as downloaded**
   - [ ] macOS, from a browser: open the `.dmg` downloaded from the release page, the manual path where a person drags the app into Applications. Observe Gatekeeper's dialog, check where a quarantined app then runs from, and confirm the app starts no server from the mounted image.
   - [ ] macOS, from `install.sh`: today it mounts the `.dmg` it downloads and copies the app out. jake-tucker/shaman#1005 switches it to the `.zip` beside the `.dmg`, the stapled app the updater installs from, which leaves the `.dmg` to the browser path alone. Walk whichever it does at the time: observe what the installed app meets on first open, and confirm it starts its server from `/Applications`.
   - [ ] Windows: observe what a draft's asset downloaded with `gh` meets on first open.
2. **Notifications**
   - [ ] Block notifications for Shaman in system settings. In Shaman’s Settings → General, check that Notifications shows a warning for All and Attention and clears it for None.
   - [ ] Select All, allow notifications in system settings and return to Shaman. The warning should disappear without reopening the sheet.
   - **Windows toast**
     - [ ] A minimized window is restored when a press arrives.
     - [ ] Behaviour under do not disturb.
     - [ ] Behaviour with a full-screen app in front.
     - [ ] Behaviour with notifications turned off for the app.
     - [ ] The icon a shortcut's toast shows.
     - [ ] How soon Windows honours a shortcut just written.
     - [ ] Whether Windows keeps an old name or icon for the id (`ai.shaman.desktop`).
3. **Keyboard, drag, and clipboard (by a person)**
   - [ ] A real drag and a real clipboard on Windows.
   - [ ] The chords on a real keyboard under a layout that is not US, AltGr, and an input method composing (with a list open too).
   - [ ] What Windows binds for itself.
   - [ ] Tab leaving the composer's field for its button.
   - [ ] Return to go on and Shift+Return to go back in a questionnaire.
4. **Trackpad**
   - [ ] The picture viewer's pinch on a trackpad.
5. **The app icon**
   - [ ] In a Dock, a Windows taskbar, and a title bar.
   - [ ] The tinted forms under a tint a person sets.
   - [ ] The plate's size and corner beside Windows 11's own icons.
6. **The screen reader's path** (with VoiceOver on a Mac and Narrator on Windows, and again whenever a bump of Rune touches its accessibility code)
   - [ ] Start the app and begin a session.
   - [ ] Send a prompt, hear "Finished", and read the answer.
   - [ ] Open a turn fold and a diff.
   - [ ] Answer an approval and a questionnaire.
   - [ ] Switch session from the sidebar.
   - [ ] Run a command from the palette and hear a dimmed one's reason.
   - [ ] Change a setting.

## The short walk

Run before each release that moves Rune's pin or the packaging, on a Mac and on Windows. Download the draft's app assets with `gh release download` and open the app as installed:

- [ ] A session opens.
- [ ] A notification shows and its press opens the session.
- [ ] A file drops in as an attachment.
- [ ] A second launch focuses the window already open.

Any other release is published unchecked, and a fault found after is fixed by the next patch release.

## Read again when a provider's pin moves

Re-check this list whenever a provider's pinned CLI/SDK version or default model changes:

- Each approval posture value's meaning (B4), read from Codex's and Copilot's vendored source and Claude's documentation and never seen on a live provider.
- A Codex `imageGeneration` item with a `fileId` in place of the bytes, and the cut MCP result, recognised from the captures of 0.167.0 (B2).
- Each provider's reasons for refusing a steer (B3).
- Whether Copilot wakes its agent for a shell that finished while a later turn worked (E15).
- What each family of model writes for a picture, Codex's rules for naming a file in a message (which arrive with its model catalog and not its CLI), and the `visualize` directive, whenever a provider's pin or its default model moves (B2).
