#!/usr/bin/env bash
# Runs a command while holding a slot for heavy work, which every checkout on the machine shares, and waits its turn for
# one, saying who holds it. A full suite or a full build uses every core by itself, so two at once only slow each other,
# and their tests fail on deadlines they meet alone.
#
#   scripts/heavy.sh <command> [<argument>...]
#   scripts/heavy.sh --held     # exits 0 where the caller runs in a slot already, and need not take one
#
# Taken within a slot it runs the command at once, so a script that takes one may run another that does.
#
# The command takes this process's place, so its exit status, its signals and its terminal are its own. The slot is a
# flock(2) held by a small process beside it, which lets go within half a second of the command ending, however it ends,
# and which nothing the command starts inherits: a daemon it leaves behind, such as sccache's server, holds no slot.
#
# Environment:
#   SHAMAN_HEAVY_SLOTS  How many run at once. Defaults to 1. 0 runs the command at once, in no slot. Set it alike for
#                       every checkout, as those that wait queue behind one another whatever number each was given.
#   SHAMAN_HEAVY_DIR    Where the locks are kept. Defaults to /tmp/shaman-heavy-<user id>, and not to anywhere under
#                       TMPDIR, which differs between shells.
#
# For macOS and Linux, and kept to what macOS's bash 3.2 runs. The lock is Perl's, which both carry, as macOS has no
# flock(1). Where there is no Perl, or the locks cannot be made, the command is run in no slot, and that is said.

set -euo pipefail

if [ $# -eq 0 ]; then
  echo "usage: $0 <command> [<argument>...]" >&2
  echo "       $0 --held" >&2
  exit 2
fi

slots=${SHAMAN_HEAVY_SLOTS:-1}
case "$slots" in
  *[!0-9]*)
    echo "$0: SHAMAN_HEAVY_SLOTS is a number of slots, not \"$slots\"" >&2
    exit 2
    ;;
esac

# SHAMAN_HEAVY_SLOT names the slot this runs in to what is run in it, and is `none` where it was decided to take none.
unslotted() {
  if [ "$1" = --held ]; then exit 0; fi
  export SHAMAN_HEAVY_SLOT=none
  exec "$@"
}

if [ "$slots" -eq 0 ] || [ "${SHAMAN_HEAVY_SLOT:-}" = none ]; then unslotted "$@"; fi
if ! command -v perl > /dev/null; then
  echo "$0: no perl to hold a slot with, so running in none" >&2
  unslotted "$@"
fi

directory=${SHAMAN_HEAVY_DIR:-/tmp/shaman-heavy-$(id -u)}
if ! { mkdir -p -m 700 "$directory" && [ -O "$directory" ] && [ -w "$directory" ]; } 2> /dev/null; then
  echo "$0: $directory is not this user's to write, so running in no slot" >&2
  unslotted "$@"
fi

# shellcheck disable=SC2016 # Perl's variables, not the shell's.
program='
use strict;
use warnings;
no warnings "exec";
use Cwd qw(getcwd);
use Fcntl qw(:DEFAULT :flock);
use POSIX qw(strftime);

my ($directory, $slots, @command) = @ARGV;

# Opened anew for each try, as a file cleaned away while it was open would be locked by nobody else.
sub try_lock {
    my ($path, $how) = @_;
    sysopen(my $file, $path, O_RDWR | O_CREAT, 0600) or die "$path: $!\n";
    flock($file, $how) or return;
    my @held = stat $file;
    my @there = stat $path;
    return @there && $held[1] == $there[1] ? $file : undef;
}

sub read_lines {
    open(my $file, "<", $_[0]) or return;
    chomp(my @lines = <$file>);
    return @lines;
}

# In a slot already: the one named is locked, and still by whoever named it to us.
if (($ENV{SHAMAN_HEAVY_SLOT} // "") =~ /^(\d+):(.+)$/) {
    my ($path, $token) = ("$directory/slot-$1", $2);
    if (-e $path && !try_lock($path, LOCK_SH | LOCK_NB) && ((read_lines($path))[0] // "") eq $token) {
        exit 0 if $command[0] eq "--held";
        exec { $command[0] } @command or die "$command[0]: $!\n";
    }
}
exit 1 if $command[0] eq "--held";

my $began = time;
my $said = "";
sub say_who_holds {
    my @holders = grep { defined } map { (read_lines("$directory/slot-$_"))[1] } 1 .. $slots;
    my $holders = join("; ", @holders) || "a command just starting";
    print STDERR "Waiting for a slot for heavy work, held by $holders\n" if $holders ne $said;
    $said = $holders;
}

# One waits at the slots and the rest wait on `queue` behind it, so they are served about in the order they came.
my $queue = try_lock("$directory/queue", LOCK_EX | LOCK_NB);
until ($queue) {
    say_who_holds();
    $queue = try_lock("$directory/queue", LOCK_EX);
}
my ($slot, $number);
until ($slot) {
    for (1 .. $slots) {
        $number = $_;
        last if $slot = try_lock("$directory/slot-$number", LOCK_EX | LOCK_NB);
    }
    last if $slot;
    say_who_holds();
    sleep 1;
}
printf STDERR "Took a slot after %d s\n", time - $began if $said;

my $me = $$;
my $token = "$me.$began." . int(rand(1e9));
my $what = join(" ", @command);
$what =~ s/\s+/ /g;
$what = substr($what, 0, 117) . "..." if length($what) > 120;
truncate($slot, 0);
syswrite($slot, sprintf("%s\nprocess %d since %s in %s: %s\n", $token, $me, strftime("%H:%M", localtime),
    getcwd() // "?", $what));

# The holder is no child of the command, which may wait for every child it has. It heeds no signal sent to the whole
# group, as the command may take a while to end by one.
my $child = fork // die "fork: $!\n";
if ($child == 0) {
    $SIG{$_} = "IGNORE" for qw(HUP INT QUIT TERM);
    my $holder = fork // POSIX::_exit(1);
    POSIX::_exit(0) if $holder;
    # Kept open, any of these would keep whoever reads what the command writes waiting.
    my $lock = fileno($slot);
    $_ == $lock or POSIX::close($_) for 0 .. 255;
    select(undef, undef, undef, 0.5) while kill(0, $me) || $!{EPERM};
    POSIX::_exit(0);
}
waitpid($child, 0);
die "fork: could not start the process that holds the slot\n" if $?;

$ENV{SHAMAN_HEAVY_SLOT} = "$number:$token";
# Perl closes its own files as it does this, the slot among them.
exec { $command[0] } @command or do {
    print STDERR "$command[0]: $!\n";
    POSIX::_exit($!{ENOENT} ? 127 : 126);
};
'
exec perl -e "$program" -- "$directory" "$slots" "$@"
