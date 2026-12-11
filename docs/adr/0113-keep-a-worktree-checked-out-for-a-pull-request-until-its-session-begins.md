# Keep a Worktree checked out for a pull request until its Session begins

Reclaim takes a Managed Worktree that no Session, pending Move or unfinished preparation names as an orphan, on first observation and with no age. That held while every Managed Worktree was made by a preparation, whose intent names it until its Session is admitted. Checking a pull request out makes one, or turns to one already there, with no preparation: its reader is still to write the Prompt that begins the Session. A sweep, or the orphan check a Session's deletion runs, took it from under them, and the Session was refused as its location had changed.

A checkout now marks the Managed Worktree it leaves as awaiting a Session, in a `shaman-awaiting-session` file holding when, beside the `shaman-managed` one of [ADR 0062](0062-prove-a-managed-worktree-by-a-marker-rather-than-its-location.md). Reclaim leaves one so marked alone, by whatever rule it found it, until `worktree.autoReclaim`'s days have passed since: the clock a failed preparation is on, for the same reason. The first Turn its Provider takes up there takes the mark away, and from then on the Worktree is judged by its Sessions as any other. Admitting a Prompt does not: one refused after that, its Session deleted, would leave the Worktree to be taken from under whoever asks again. The mark is written whole or not at all, and one that says no time, or one yet to come, is read as made when its file was last written: never as no mark, and never for good.

## Considered Options

- **Give every orphan a short age**: rejected because no age is long enough for a Prompt left to be written tomorrow, and it delays the Worktree a deleted Session leaves, which is wanted gone at once.
- **Record a preparation intent for the checkout**: rejected because an intent carries a Session and a Prompt already decided on, which rejoining and recovery act on, and neither exists yet.
- **Remember it in the Server's memory**: rejected because the first sweep runs a second after a restart.

## Consequences

Reclaim judges the mark under the Repository's mutation guard, which a checkout holds, so a pass that listed the Worktree before it was turned to again still leaves it. A Worktree checked out and never used stands for the threshold rather than until the next sweep. One whose Session is deleted before any Turn ran there does too.
