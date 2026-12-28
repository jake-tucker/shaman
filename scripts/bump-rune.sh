#!/usr/bin/env bash
# Moves Shaman's pin of Rune to another revision of Rune's `dev`, doing what a bump needs no judgement for, and says
# what is left. The procedure it is one step of is "Rune's pin" in `crates/shaman-desktop/AGENTS.md`.
#
# Usage: scripts/bump-rune.sh <rev>
#
# <rev> is the hash of a commit of https://github.com/anomalyco/rune, full or abbreviated to seven characters or more:
# one on `dev`, or another named by its full hash. It may not come before the pinned revision. A branch or any other
# expression is refused: a bump goes to a commit chosen for its CI, not to wherever a branch stands.
#
# The pin as committed (`HEAD`) is what a bump starts from: its revision is the one moved from, and its lock is the
# one each difference is read against to tell whether the bump brought it. So the script may run again on its own
# work: after picking a crate with Cargo by hand, run it again with the same <rev> to see what is left.
#
# What it does, in the order of the sections below:
#   1. Rune at <rev>: fetches Rune's history and reads its `Cargo.toml`, `Cargo.lock`, toolchain file and
#      `scripts/check_rune_pins.py` at <rev>.
#   2. The toolchain: says first whether Rune's is above Shaman's. It changes no toolchain.
#   3. The pin's lines: the revision on every Rune line in `crates/shaman-desktop/Cargo.toml`, and the
#      patches of Rune's in the root's `[patch.crates-io]` made exactly Rune's list at <rev>: none where Rune patches
#      nothing. Copies Rune's `check_rune_pins.py` over the pin check's copy where its text changed.
#   4. The lock, through Cargo: raises every crate both locks hold on one semver line to at least Rune's version (to
#      Rune's own where it can, together to the newest they may take where crates pin each other exactly), holds every
#      crate only Rune brings in at Rune's version, and has Cargo pick again each dependency edge that left the semver
#      line Rune's lock has, or the one the lock had before, keeping a pick only where it leaves fewer differences.
#   5. The checks: that the lock resolves (`cargo metadata --locked`); the three rules of the pin, read here (every Rune
#      line names Rune's URL and <rev>, the root's patches of Rune's are exactly Rune's list, its own path patches
#      (ADR-0121) apart, and the lock holds that one Rune commit);
#      and Rune's own pin check, `crates/shaman-desktop/ci/check-rune-pins.sh`, where Python 3.11 is at hand.
#   6. What changed in Rune: whether its resolution of a Linux desktop's dark form changed, and its changelog entries
#      between the two revisions.
#   7. What still differs from Rune's lock: versions below Rune's, crates only Rune brings in at another version, edges
#      on another line, and the crates above Rune's that the rule allows, each the bump brought marked [new].
#
# Everything it does to `Cargo.lock` it does through Cargo, with `cargo metadata` and `cargo update`; a pick that
# leaves more differences is undone by putting back the lock Cargo wrote before it. It adds no `[patch]` entry that
# Rune's manifest does not hold, and edits no toolchain.
#
# Exit status:
#   0  The pin is at <rev>, the lock resolves, the pin's rules hold (Rune's own check passed, or could not run and says
#      so), Rune's toolchain is not above Shaman's, and every difference from Rune's lock was there before the bump
#      (AGENTS.md says why each stands).
#   1  It stopped short, saying why: Rune or <rev> not to be had, <rev> before the pin, a file of Rune's missing, a lock
#      it cannot read, Cargo failing to resolve, a rule of the pin broken, or Rune's pin check failing. What it had
#      written stays, for `git diff` to show and `git checkout` to undo.
#   2  Usage, a <rev> that is not a commit's hash among it.
#   3  It finished and left a judgement: a difference from Rune's lock that the lock did not have before the bump (a
#      crate that would not move, an edge it could not bring back), or a toolchain of Rune's that is above Shaman's or
#      that this cannot compare with it.
#
# Environment:
#   PYTHON  The interpreter Rune's pin check runs with, as in `crates/shaman-desktop/ci/check-rune-pins.sh`.
#
# Kept to what macOS's bash 3.2 runs, and to what Git Bash on Windows has: no Python, and only POSIX `sed`, `grep` and
# `awk`. The awk programs read every quoted field by splitting on its quotes and never end a pattern with `.*$`, which
# some builds of mawk, Debian's and Ubuntu's `awk`, do not match where it would match nothing.

set -Eeuo pipefail

usage() {
    echo "usage: scripts/bump-rune.sh <rev>, <rev> the hash of a commit of Rune's, full or seven characters or more" >&2
    exit 2
}
[ "$#" -eq 1 ] || usage
printf '%s\n' "$1" | grep -Eq '^[0-9a-f]{7,40}$' || usage
wanted=$1

fail() {
    echo "error: $*" >&2
    exit 1
}
# Anything else that fails stops the script with the status for stopping short.
trap 'fail "stopped at line $LINENO of scripts/bump-rune.sh, on a command that failed"' ERR

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
url=https://github.com/anomalyco/rune
# The URL as a sed pattern.
url_pattern=$(printf '%s' "$url" | sed 's/[.\/]/\\&/g')
desktop=crates/shaman-desktop/Cargo.toml
pin_check=crates/shaman-desktop/ci/check-rune-pins.sh
pin_check_copy=crates/shaman-desktop/ci/check_rune_pins.py
tab=$(printf '\t')
# How many rounds moving crates to Rune's versions takes at most: each round is a pass over what still differs.
rounds=20

for tool in git cargo awk sed grep sort comm cmp tr; do
    command -v "$tool" > /dev/null || fail "$tool is not on PATH"
done
git rev-parse -q --verify HEAD > /dev/null || fail "this checkout has no commit to read the pin from"

scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
log="$scratch/cargo.log"

# The awk programs, each written where awk reads it, and each run after the helpers they share.

cat > "$scratch/common.awk" << 'EOF'
# A line without the carriage return a CRLF file ends it with.
function chomp(s) { return (substr(s, length(s)) == "\r") ? substr(s, 1, length(s) - 1) : s }
# The first quoted string in a line.
function quoted(s,   q) { split(s, q, "\""); return q[2] }
# A version without its pre-release and build metadata.
function core(v,   i) { i = match(v, /[-+]/); return i ? substr(v, 1, i - 1) : v }
# The semver line a version is on: 1.4.2 is on 1, 0.3.1 on 0.3, 0.0.2 on 0.0.2.
function semline(v,   p) {
    split(core(v), p, ".")
    if (p[1] + 0 > 0) return p[1]
    if (p[2] + 0 > 0) return "0." p[2]
    return "0.0." p[3]
}
# -1, 0 or 1 as x is below, equal to or above y in semver precedence, build metadata ignored. Takes a toolchain's
# dotted version too.
function vcmp(x, y,   xp, yp, a, b, i) {
    if (i = index(x, "+")) x = substr(x, 1, i - 1)
    if (i = index(y, "+")) y = substr(y, 1, i - 1)
    xp = ""; yp = ""
    if (i = index(x, "-")) { xp = substr(x, i + 1); x = substr(x, 1, i - 1) }
    if (i = index(y, "-")) { yp = substr(y, i + 1); y = substr(y, 1, i - 1) }
    split(x, a, "."); split(y, b, ".")
    for (i = 1; i <= 3; i++) {
        if (a[i] + 0 < b[i] + 0) return -1
        if (a[i] + 0 > b[i] + 0) return 1
    }
    if (xp == yp) return 0
    if (xp == "") return 1
    if (yp == "") return -1
    return (xp < yp) ? -1 : 1
}
# What a difference a bump owes a look is known by, apart from its versions, so that one the lock had before the bump
# reads the same after it; "" for a difference that is owed nothing.
function owedkey() {
    if ($1 == "below" || $1 == "held") return $1 "\t" $2 "\t" semline($3)
    if ($1 == "edge") return $1 "\t" $2 "\t" semline($3) "\t" $4 "\t" $5 "\t" $6
    return ""
}
EOF

# One lock file, given twice: a record a line, tab-separated, for each package and each dependency edge, every edge
# resolved to the version it names, as the lock names a dependency by its bare name where it holds one version of it.
#   P name version kind          kind is registry, git or path (a workspace member)
#   D name version dep version
# A source of a kind it does not know stops it, with status 1.
cat > "$scratch/lockdb.awk" << 'EOF'
function done_package(   i, n, f, v) {
    if (name == "") return
    if (pass == 1) { only[name] = version }
    else {
        print "P\t" name "\t" version "\t" kind
        for (i = 1; i <= ndeps; i++) {
            n = split(deps[i], f, " ")
            v = (n >= 2) ? f[2] : only[f[1]]
            print "D\t" name "\t" version "\t" f[1] "\t" v
        }
    }
    name = ""; ndeps = 0
}
FNR == 1 { done_package(); pass++; inpackage = 0; indeps = 0 }
{ $0 = chomp($0) }
/^\[\[package\]\]/ { done_package(); inpackage = 1; version = ""; kind = "path"; next }
!inpackage { next }
indeps && /^\]/ { indeps = 0; next }
indeps { deps[++ndeps] = quoted($0); next }
/^name = / { name = quoted($0); next }
/^version = / { version = quoted($0); next }
/^source = / {
    source = quoted($0)
    if (index(source, "registry+") == 1 || index(source, "sparse+") == 1) kind = "registry"
    else if (index(source, "git+") == 1) kind = "git"
    else { print FILENAME ": a source this does not know: " source | "cat 1>&2"; unknown = 1 }
    next
}
/^dependencies = \[/ { indeps = 1; next }
/^$/ { done_package(); inpackage = 0 }
END { done_package(); exit unknown }
EOF

# Compares the workspace's lock with Rune's and, optionally, the lock before the bump, all as lockdb records: its
# arrays take the prefix lock, rune and before for the three. A package is a name on a semver line. A crate the rest of
# the workspace builds is one the lock's graph reaches from a workspace member other than the desktop app (app); every
# other crate is one only Rune brings in. Prints one difference a line, tab-separated:
#   below name ours rune      the rest of the workspace builds it too, and it is below Rune's version
#   held  name ours rune      only Rune brings it in, and it is at another version than Rune's
#   above name ours rune      the rest of the workspace builds it too, above Rune's version: the rule allows it
#   apart name ours rune      both locks hold it, on no line in common: Rune's lock holds it for what is not built here
#   edge  name version dep ours wanted against nudge moved
#                             its edge to dep is on other lines (ours) than Rune's lock has (against is rune) or, for a
#                             crate Rune's lock does not hold, than the lock had before (against is before); nudge is
#                             the version of dep this lock holds on a wanted line, or - where it holds none; moved is
#                             the version of dep the edge is at
cat > "$scratch/compare.awk" << 'EOF'
BEGIN { FS = OFS = "\t" }
function addline(set, l) { return index(" " set " ", " " l " ") ? set : (set == "" ? l : set " " l) }
function within(set, l) { return index(" " set " ", " " l " ") > 0 }
function sameset(x, y,   p, n, i) {
    n = split(x, p, " "); for (i = 1; i <= n; i++) if (!within(y, p[i])) return 0
    n = split(y, p, " "); for (i = 1; i <= n; i++) if (!within(x, p[i])) return 0
    return 1
}
$1 == "P" {
    k = $2 SUBSEP semline($3)
    if (FILENAME == lockfile) {
        lockver[k] = $3; lockkind[k] = $4; locklines[$2] = addline(locklines[$2], semline($3)); order[++n] = k
        if ($4 == "path" && $2 != app) queue[++tail] = k
    } else if (FILENAME == runefile) {
        runever[k] = $3; runekind[k] = $4; runelines[$2] = addline(runelines[$2], semline($3))
    } else beforever[k] = $3
    next
}
$1 == "D" {
    k = $2 SUBSEP semline($3)
    if (FILENAME == lockfile) {
        lockdep[k, $4] = addline(lockdep[k, $4], semline($5)); out[k] = out[k] " " $4 "@" semline($5)
    } else if (FILENAME == runefile) runedep[k, $4] = addline(runedep[k, $4], semline($5))
    else beforedep[k, $4] = addline(beforedep[k, $4], semline($5))
}
# Marks built every package the lock's graph reaches from the queue of workspace members.
function reach(   head, k, m, j, to, d) {
    for (head = 1; head <= tail; head++) {
        k = queue[head]
        if (k in built) continue
        built[k] = 1
        m = split(out[k], to, " ")
        for (j = 1; j <= m; j++) { split(to[j], d, "@"); queue[++tail] = d[1] SUBSEP d[2] }
    }
}
# The below, held, above and apart lines.
function versions(   i, k, kn, name, c, m, j, ls, common) {
    for (i = 1; i <= n; i++) {
        k = order[i]; split(k, kn, SUBSEP); name = kn[1]
        if ((k in runever) && lockkind[k] == "registry" && runekind[k] == "registry") {
            c = vcmp(lockver[k], runever[k])
            if (!(k in built) && c != 0) print "held", name, lockver[k], runever[k]
            else if (c < 0) print "below", name, lockver[k], runever[k]
            else if (c > 0) print "above", name, lockver[k], runever[k]
        }
        if (!(name in seen) && (name in runelines) && lockkind[k] == "registry") {
            seen[name] = 1; common = 0; m = split(locklines[name], ls, " ")
            for (j = 1; j <= m; j++) if (within(runelines[name], ls[j])) common = 1
            if (!common) print "apart", name, locklines[name], runelines[name]
        }
    }
}
# The edge lines.
function edges(   key, kk, k, dep, want, against, nudge, m, j, ls, mv) {
    for (key in lockdep) {
        split(key, kk, SUBSEP); k = kk[1] SUBSEP kk[2]; dep = kk[3]
        if (k in runever) { if (!((k, dep) in runedep)) continue; want = runedep[k, dep]; against = "rune" }
        else if (k in beforever) {
            if (!((k, dep) in beforedep)) continue
            want = beforedep[k, dep]; against = "before"
        }
        else continue
        if (sameset(lockdep[key], want)) continue
        nudge = "-"; m = split(want, ls, " "); split(lockdep[key], mv, " ")
        for (j = 1; j <= m; j++) if ((dep SUBSEP ls[j]) in lockver) { nudge = lockver[dep, ls[j]]; break }
        print "edge", kk[1], lockver[k], dep, lockdep[key], want, against, nudge, lockver[dep, mv[1]]
    }
}
END { reach(); versions(); edges() }
EOF

# The differences a comparison owes a look, by owedkey.
cat > "$scratch/owed.awk" << 'EOF'
BEGIN { FS = "\t" }
{ k = owedkey(); if (k != "") print k }
EOF

# What still differs, for a person to read. Reads the differences owed before the bump, the crates that would not
# move (kind, name, version, Rune's version) and the comparison as it stands.
cat > "$scratch/report.awk" << 'EOF'
BEGIN { FS = "\t" }
FILENAME == ARGV[1] { had[$0] = 1; next }
FILENAME == ARGV[2] { stuck[$2 "@" $3] = 1; next }
{
    k = owedkey(); tag = (k != "" && !(k in had)) ? "  [new]" : ""
    stays = (($2 "@" $3) in stuck) ? ": Cargo would not move it" : ""
}
$1 == "below" { below = below "    " $2 " " $3 ", Rune's " $4 stays tag "\n" }
$1 == "held" { held = held "    " $2 " " $3 ", Rune's " $4 stays tag "\n" }
$1 == "edge" {
    edge = edge "    " $2 " " $3 " -> " $4 " " $5 ", where "
    edge = edge ($7 == "rune" ? "Rune's lock has " : "it had before the bump ")
    edge = edge $6 ($8 == "-" ? " (this lock holds no " $4 " " $6 ")" : "") tag "\n"
}
$1 == "apart" { apart = apart "    " $2 " " $3 ", Rune's " $4 "\n" }
$1 == "above" { above = above "    " $2 " " $3 ", Rune's " $4 "\n" }
END {
    if (below != "") printf "  Below Rune's version, which is the floor:\n%s", below
    if (held != "") printf "  Brought in by Rune alone, at another version than Rune's:\n%s", held
    if (edge != "") printf "  A dependency on another semver line:\n%s", edge
    if (below held edge == "") print "  Nothing a bump owes a look."
    if (apart != "") printf "  On no line Rune's lock holds it on, held there for what is not built here:\n%s", apart
    if (above != "") printf "  Above Rune's version, which the rule allows for what the rest of the workspace builds:\n"
    printf "%s", above
}
EOF

# The crates a manifest's `[patch.crates-io]` patches, one a line, in its order.
cat > "$scratch/patched.awk" << 'EOF'
{ $0 = chomp($0) }
/^\[/ { inside = ($0 == "[patch.crates-io]"); next }
inside && match($0, /^[A-Za-z0-9_-]+ *=/) { match($0, /^[A-Za-z0-9_-]+/); print substr($0, 1, RLENGTH) }
EOF

# The root's patches of Rune's at rev, given the crates Rune patches (want, space-separated): each Rune still patches
# keeps its line, at rev; each it no longer patches goes; each it newly patches is added after the last, in the line
# ending of the line that ends the section. Exits 3 where the root has no `[patch.crates-io]`.
cat > "$scratch/repatch.awk" << 'EOF'
BEGIN { n = split(want, w, " "); for (i = 1; i <= n; i++) wanted[w[i]] = 1 }
function close_section(   i) {
    if (!inside) return
    for (i = 1; i <= n; i++) if (!(w[i] in have)) print w[i] " = { git = \"" url "\", rev = \"" rev "\" }" eol
    printf "%s", kept; kept = ""; inside = 0
}
{ line = chomp($0); eol = (line == $0) ? "" : "\r" }
/^\[/ { close_section(); if (line == "[patch.crates-io]") { inside = 1; found = 1 } print; next }
inside && index(line, "{ git = \"" url "\"") && match(line, /^[A-Za-z0-9_-]+/) {
    name = substr(line, 1, RLENGTH)
    if (!(name in wanted)) next
    have[name] = 1
    sub(/rev = "[0-9a-f]*"/, "rev = \"" rev "\"")
    printf "%s", kept; kept = ""; print; next
}
inside { kept = kept $0 "\n"; next }
{ print }
END { close_section(); if (!found) exit 3 }
EOF

# The channel a toolchain file names: `channel = "…"` or `'…'` in a `rust-toolchain.toml` or a `rust-toolchain`
# written as TOML, or the one line of an older `rust-toolchain`; nothing where it names none.
cat > "$scratch/channel.awk" << 'EOF'
{ line = chomp($0) }
match(line, /^channel *= *["']/) {
    value = substr(line, RLENGTH + 1); quote = substr(line, RLENGTH, 1)
    print substr(value, 1, index(value, quote) - 1); exit
}
NR == 1 && line ~ /^[A-Za-z0-9._-]+$/ { print line; exit }
EOF

# lockdb <lock> <out>: the lock's records, each checked to hold a name, a version and a kind with no quote in any, so
# that an awk that reads the lock wrongly stops the script instead of reporting what it misread.
lockdb() {
    awk -f "$scratch/common.awk" -f "$scratch/lockdb.awk" "$1" "$1" > "$2" ||
        fail "$1 holds what this cannot read (said above)"
    if ! awk -F '\t' '
        ($1 == "P" && ($2 == "" || $3 == "" || $4 == "")) || ($1 == "D" && ($4 == "" || $5 == "")) || index($0, "\"") {
            print "  " $0; bad = 1
        }
        END { exit bad || NR == 0 }
    ' "$2" >&2; then
        fail "the records above, read from $1 by $(command -v awk), are not whole: the lock is malformed, or this awk
reads it wrongly, which running under another awk tells"
    fi
}
# compare <lock's records> <Rune's lock's records> <the records before the bump, or an empty file> <out>
compare() {
    awk -v lockfile="$1" -v runefile="$2" -v beforefile="$3" -v app=shaman-desktop \
        -f "$scratch/common.awk" -f "$scratch/compare.awk" "$1" "$2" "$3" | LC_ALL=C sort > "$4"
}
# owed <comparison> <out>
owed() {
    awk -f "$scratch/common.awk" -f "$scratch/owed.awk" "$1" | LC_ALL=C sort > "$2"
}
# The lock as it stands against Rune's at <rev>, and how many differences it owes a look.
compare_now() {
    lockdb Cargo.lock "$scratch/now.db"
    compare "$scratch/now.db" "$scratch/rune.db" "$scratch/before.db" "$scratch/now.cmp"
    owed "$scratch/now.cmp" "$scratch/now.owed"
    owing=$(awk 'END { print NR }' "$scratch/now.owed")
}
# patched <manifest>: the crates it patches, one a line.
patched() {
    awk -f "$scratch/common.awk" -f "$scratch/patched.awk" "$1"
}
# channel <toolchain file>
channel() {
    awk -f "$scratch/common.awk" -f "$scratch/channel.awk" "$1"
}
# update <cargo update's arguments>: its output kept in the log, and its status.
update() {
    cargo update "$@" < /dev/null > "$log" 2>&1
}
# overwrite <file> <its new contents>, keeping the file's mode.
overwrite() {
    cat "$2" > "$1"
}

# 1. Rune at <rev>.

# The pin as committed, which the bump moves from.
git show "HEAD:$desktop" > "$scratch/desktop-before.toml" || fail "HEAD has no $desktop"
pinned=$(sed -n "s/^rune = { git = \"$url_pattern\", rev = \"\([0-9a-f]*\)\".*/\1/p" "$scratch/desktop-before.toml")
[ -n "$pinned" ] || fail "$desktop names no revision of Rune at HEAD"

echo "Reading Rune's history from $url..."
rune_git() {
    git --git-dir="$scratch/rune.git" "$@"
}
# In Rune's object format, whatever this Git makes a repository in by default.
git init -q --bare --object-format=sha1 "$scratch/rune.git"
rune_git remote add origin "$url"
# Commits only: the trees and files read below are fetched as they are read.
rune_git fetch -q --filter=tree:0 origin +refs/heads/dev:refs/heads/dev || fail "could not fetch Rune's dev from $url"
for rev in "$pinned" "$wanted"; do
    if ! rune_git rev-parse -q --verify "$rev^{commit}" > /dev/null; then
        rune_git fetch -q --filter=tree:0 origin "$rev" 2> /dev/null ||
            fail "Rune has no commit $rev that this can fetch: name one on dev, or another by its full hash"
    fi
done
rune_git rev-parse -q --verify "$wanted^{commit}" > /dev/null || fail "Rune has no one commit whose hash begins $wanted"
new=$(rune_git rev-parse -q --verify "$wanted^{commit}")
case "$new" in
    "$wanted"*) ;;
    *) fail "$wanted names $new, whose hash does not begin with it: name a commit by its hash" ;;
esac
if ! rune_git merge-base --is-ancestor "$pinned" "$new"; then
    fail "$new does not come after the pinned $pinned: the pin moves forward along Rune's dev"
fi
if ! rune_git merge-base --is-ancestor "$new" refs/heads/dev; then
    echo "warning: $new is not on Rune's dev, which the pin follows"
fi
read_rune() { # read_rune <rev> <path> <out>
    rune_git show "$1:$2" > "$3" 2> /dev/null || fail "Rune has no $2 at $1"
}
read_rune "$new" Cargo.toml "$scratch/rune.toml"
read_rune "$new" Cargo.lock "$scratch/rune.lock"
read_rune "$new" scripts/check_rune_pins.py "$scratch/check_rune_pins.py"
read_rune "$pinned" Cargo.lock "$scratch/rune-before.lock"
: > "$scratch/rune-toolchain"
for file in rust-toolchain.toml rust-toolchain; do
    if rune_git show "$new:$file" > "$scratch/rune-toolchain" 2> /dev/null; then
        break
    fi
    : > "$scratch/rune-toolchain"
done
if [ "$new" = "$pinned" ]; then
    echo "Rune is pinned at $new already: reconciling the lock with Rune's."
else
    echo "Moving Rune from $pinned to $new, $(rune_git rev-list --count "$pinned..$new") commits on."
fi

# 2. The toolchain, said first, since where it is above Shaman's it moves first.

status=0
shaman_channel=$(channel rust-toolchain.toml)
rune_channel=$(channel "$scratch/rune-toolchain")
dotted='^[0-9]+(\.[0-9]+)*$'
if printf '%s\n' "$shaman_channel" | grep -Eq "$dotted" && printf '%s\n' "$rune_channel" | grep -Eq "$dotted"; then
    echo 'BEGIN { print (vcmp(x, y) > 0) ? "yes" : "no" }' > "$scratch/above.awk"
    above=$(awk -v x="$rune_channel" -v y="$shaman_channel" -f "$scratch/common.awk" -f "$scratch/above.awk")
else
    above=unknown
fi
case "$above" in
    yes)
        echo "Toolchain: Rune's $rune_channel is above Shaman's $shaman_channel. Move rust-toolchain.toml to it first,"
        echo "in a commit of its own: this script changes no toolchain."
        status=3
        ;;
    no) echo "Toolchain: Rune's $rune_channel is not above Shaman's $shaman_channel." ;;
    *)
        echo "Toolchain: Rune names \"$rune_channel\" and Shaman \"$shaman_channel\", which this cannot compare: read"
        echo "Rune's toolchain file at $new and Shaman's rust-toolchain.toml."
        status=3
        ;;
esac

# 3. The pin's lines.

# None where Rune patches nothing, which its manifest must be whole to say.
grep -q '^\[workspace\]' "$scratch/rune.toml" || fail "Rune's Cargo.toml at $new holds no workspace: read it before going on"
rune_patches=$(patched "$scratch/rune.toml" | tr '\n' ' ')
sed "/git = \"$url_pattern\"/s/rev = \"[0-9a-f]*\"/rev = \"$new\"/" "$desktop" > "$scratch/desktop.toml"
overwrite "$desktop" "$scratch/desktop.toml"
awk -v rev="$new" -v url="$url" -v want="$rune_patches" -f "$scratch/common.awk" -f "$scratch/repatch.awk" \
    Cargo.toml > "$scratch/root.toml" || fail "the root Cargo.toml has no [patch.crates-io] to hold Rune's patches"
overwrite Cargo.toml "$scratch/root.toml"
# Compared as text, whatever the line endings of this checkout.
tr -d '\r' < "$scratch/check_rune_pins.py" > "$scratch/check_rune_pins.rune"
tr -d '\r' < "$pin_check_copy" > "$scratch/check_rune_pins.ours"
if ! cmp -s "$scratch/check_rune_pins.rune" "$scratch/check_rune_pins.ours"; then
    overwrite "$pin_check_copy" "$scratch/check_rune_pins.py"
    echo "Rune's scripts/check_rune_pins.py changed: copied it over $pin_check_copy."
fi

# 4. The lock, through Cargo.

lockdb "$scratch/rune.lock" "$scratch/rune.db"
git show HEAD:Cargo.lock > "$scratch/before.lock" || fail "HEAD has no Cargo.lock"
lockdb "$scratch/before.lock" "$scratch/before.db"
lockdb "$scratch/rune-before.lock" "$scratch/rune-before.db"
: > "$scratch/empty.db"
# What differed from Rune's lock before the bump, which what differs after it is read against.
compare "$scratch/before.db" "$scratch/rune-before.db" "$scratch/empty.db" "$scratch/before.cmp"
owed "$scratch/before.cmp" "$scratch/before.owed"

echo "Resolving with Cargo..."
if ! cargo metadata --format-version 1 < /dev/null > /dev/null 2> "$log"; then
    cat "$log" >&2
    fail "Cargo could not resolve the workspace with Rune at $new"
fi

# Moves every crate below Rune's version, and every crate only Rune brings in, to Rune's version, round after round
# while any moves, since one crate's move can free another's. Crates that pin each other exactly (the `wasm-bindgen`
# family) move only together: where a round moves nothing, the crates the rest of the workspace builds that are still
# below Rune's are updated together, to the newest each may take, which the rule allows. What would not move stays.
echo "Moving crates to Rune's versions..."
round=0
tried=""
while [ "$round" -lt "$rounds" ]; do
    round=$((round + 1))
    compare_now
    moved=0
    : > "$scratch/stuck"
    rm -f "$scratch"/stuck@*
    awk -F '\t' -v OFS='\t' '$1 == "below" || $1 == "held" { print $1, $2, $3, $4 }' "$scratch/now.cmp" \
        > "$scratch/moves"
    while IFS="$tab" read -r kind name version rune_version; do
        if update -p "$name@$version" --precise "$rune_version"; then
            echo "  $name $version -> $rune_version"
            moved=$((moved + 1))
        else
            printf '%s\t%s\t%s\t%s\n' "$kind" "$name" "$version" "$rune_version" >> "$scratch/stuck"
            # Cargo's first error, for saying why.
            awk '/^error/ { on = 1 } on && NF == 0 { exit } on && shown < 8 { print "      " $0; shown++ }' "$log" \
                > "$scratch/stuck@$name@$version"
        fi
    done < "$scratch/moves"
    [ "$moved" -eq 0 ] || continue
    together=$(awk -F '\t' '$1 == "below" { printf " -p %s@%s", $2, $3 }' "$scratch/stuck")
    # Once for each set of crates, since an update that moves no version can still move an edge.
    if [ -z "$together" ] || [ "$together" = "$tried" ]; then
        break
    fi
    tried=$together
    cp Cargo.lock "$scratch/unmoved.lock"
    # shellcheck disable=SC2086 # one -p and one crate a word
    update $together || true
    if cmp -s Cargo.lock "$scratch/unmoved.lock"; then
        break
    fi
    echo "  together:$together"
done

# Has Cargo pick each edge on another line again. A nudge is `cargo update -p <crate>@<version> --precise <version>`,
# which moves no version and makes Cargo pick again the edges it touches. Cargo picks again on every resolve an edge
# whose requirement spans several lines the lock holds, so a nudge that brings one edge back can move others away: so
# each nudge that leaves no fewer differences is followed by one nudge of each dependency an edge then moved to, before
# it is undone. A nudge is kept where it leaves fewer differences, until none does.
echo "Picking dependencies on another line again..."
# nudge <crate>@<version>, then the comparison; fails where Cargo does.
nudge() {
    update -p "$1" --precise "${1##*@}" && compare_now
}
# edge_nudges <out>: for each edge on another line, the dependency it moved to, the crate that has it, and the
# dependency on the line wanted, each once.
edge_nudges() {
    awk -F '\t' '$1 == "edge" { print $4 "@" $9; print $2 "@" $3; if ($8 != "-") print $4 "@" $8 }' \
        "$scratch/now.cmp" | awk '!seen[$0]++' > "$1"
}
# moved_to_nudges <out>: the dependency each edge on another line moved to, each once.
moved_to_nudges() {
    awk -F '\t' '$1 == "edge" { print $4 "@" $9 }' "$scratch/now.cmp" | awk '!seen[$0]++' > "$1"
}
improved=1
while [ "$improved" -eq 1 ]; do
    improved=0
    compare_now
    start=$owing
    edge_nudges "$scratch/nudges"
    while read -r spec; do
        cp Cargo.lock "$scratch/base.lock"
        if nudge "$spec"; then
            if [ "$owing" -lt "$start" ]; then
                improved=1
            else
                cp Cargo.lock "$scratch/step.lock"
                moved_to_nudges "$scratch/follow"
                while read -r follow; do
                    if nudge "$follow" && [ "$owing" -lt "$start" ]; then
                        spec="$spec, then $follow"
                        improved=1
                        break
                    fi
                    cp "$scratch/step.lock" Cargo.lock
                done < "$scratch/follow"
            fi
        fi
        if [ "$improved" -eq 1 ]; then
            echo "  through $spec: $start differences to $owing"
            break
        fi
        cp "$scratch/base.lock" Cargo.lock
    done < "$scratch/nudges"
done
compare_now

# 5. The checks.

if ! cargo metadata --locked --format-version 1 < /dev/null > /dev/null 2> "$log"; then
    cat "$log" >&2
    fail "the lock does not resolve as it stands (cargo metadata --locked)"
fi
# The pin's three rules, which Rune's own check holds too, read here so that they hold where it cannot run.
rune_line="git = \"$url\", rev = \"$new\""
manifests=$(git ls-files -- '*Cargo.toml')
# shellcheck disable=SC2086 # one tracked manifest a word; none has a space in its path
astray=$(grep -n -F 'anomalyco/rune' $manifests | grep -v -F "$rune_line" || true)
[ -z "$astray" ] || fail "a Rune line names another URL or revision than $url at $new:
$astray"
# Only the patches that name Rune: the root's own path patches (ADR-0121) are not the pin's.
grep -F "git = \"$url\"" Cargo.toml > "$scratch/root-rune-lines" || true
{ echo '[patch.crates-io]'; cat "$scratch/root-rune-lines"; } > "$scratch/root-rune.toml"
patched "$scratch/root-rune.toml" | LC_ALL=C sort > "$scratch/patches.ours"
printf '%s' "$rune_patches" | tr ' ' '\n' | sed '/^$/d' | LC_ALL=C sort > "$scratch/patches.rune"
if ! cmp -s "$scratch/patches.ours" "$scratch/patches.rune"; then
    fail "the root patches $(tr '\n' ' ' < "$scratch/patches.ours")where Rune patches exactly: ${rune_patches:-nothing}"
fi
rune_source="source = \"git+$url?rev=$new#$new\""
sources=$(tr -d '\r' < Cargo.lock | grep '^source = ' | grep -F 'anomalyco/rune' | LC_ALL=C sort -u || true)
[ "$sources" = "$rune_source" ] || fail "Cargo.lock holds another Rune source than $rune_source:
$sources"
pin_rules="held"
pin_check_status=0
"$pin_check" || pin_check_status=$?
case "$pin_check_status" in
    0) pin_check_result="passed" ;;
    3) pin_check_result="not run, since it needs Python 3.11 or newer (PYTHON= names one)" ;;
    *) fail "Rune's pin check failed" ;;
esac

# 6. What changed in Rune.

echo
if [ "$new" != "$pinned" ]; then
    preferences=crates/rune-host/src/platform/preferences.rs
    if ! rune_git cat-file -e "$new:$preferences" 2> /dev/null; then
        echo "Linux's dark form: Rune has no $preferences at $new: find where it now resolves a desktop with no portal."
    elif rune_git diff --quiet "$pinned" "$new" -- "$preferences"; then
        echo "Linux's dark form: $preferences is unchanged."
    else
        echo "Linux's dark form: $preferences changed: read that resolve_linux_dark still resolves a desktop whose"
        echo "portal does not answer to dark."
    fi
    echo
    echo "Rune's changelog from ${pinned:0:8} to ${new:0:8}:"
    rune_git diff --no-color --unified=0 "$pinned" "$new" -- CHANGELOG.md changelog > "$scratch/changelog.diff"
    awk '
        /^\+\+\+ / { path = substr($0, 7); next }
        /^\+/ { if (path != shown) { print "  " path ":"; shown = path } print "    " substr($0, 2); any = 1 }
        END { if (!any) print "  (no entries)" }
    ' "$scratch/changelog.diff"
    echo
fi

# 7. What still differs.

echo "The pin's rules: $pin_rules. Rune's own pin check: $pin_check_result."
echo
echo "What still differs from Rune's lock at ${new:0:8}:"
awk -f "$scratch/common.awk" -f "$scratch/report.awk" "$scratch/before.owed" "$scratch/stuck" "$scratch/now.cmp"
for file in "$scratch"/stuck@*; do
    [ -s "$file" ] || continue
    crate=${file##*/stuck@}
    echo "  What Cargo said of ${crate%@*} ${crate##*@}:"
    cat "$file"
done

if [ -n "$(LC_ALL=C comm -13 "$scratch/before.owed" "$scratch/now.owed")" ]; then
    echo
    echo "Marked [new]: not there before the bump. Each is a judgement: see \"Rune's pin\" in"
    echo "crates/shaman-desktop/AGENTS.md."
    status=3
fi
exit "$status"
