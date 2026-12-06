#!/usr/bin/env bash
# Installs Shaman from its GitHub releases on Linux and macOS; re-running it upgrades the install in place.
#
#   curl -fsSL https://raw.githubusercontent.com/jake-tucker/shaman/main/scripts/install.sh | bash
#
# Environment:
#   SHAMAN_VERSION      Release to install, e.g. v0.1.1. Defaults to the latest release.
#   SHAMAN_INSTALL_DIR  Directory the CLI (and on Linux, desktop) binary goes in. Defaults to ~/.local/bin.
#   SHAMAN_DESKTOP      Set to 1 to install the desktop app as well, or 0 to skip it, silencing the question.
#   SHAMAN_YES          Set to 1 to answer yes to stopping Shaman and updating PATH, for unattended installs.
#                       Does not answer whether to install the desktop app.
#
# Talks only to GitHub's release pages and downloads, never its API, whose anonymous rate limit is shared by
# everyone behind one IP address. Kept to what macOS's bash 3.2 runs.

set -euo pipefail

REPO=jake-tucker/shaman
RELEASES=${SHAMAN_RELEASES_URL:-https://github.com/$REPO/releases}
# The app's identity on every platform: macOS bundle id, Linux app id, desktop entry, and icons.
# Never change it lightly: notifications, launchers, and upgrades bind to it.
APP_ID=ai.shaman.desktop

_INSTALL_TMP=

cleanup() {
  if [ -n "$_INSTALL_TMP" ] && [ -d "$_INSTALL_TMP" ]; then
    rm -rf "$_INSTALL_TMP"
    _INSTALL_TMP=
  fi
}

say() {
  printf '%s\n' "$*"
}

fail() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

need() {
  command -v "$1" > /dev/null 2>&1 || fail "$1 is required to install Shaman."
}

# Piped into bash, stdin is this script, so questions are asked of the terminal itself.
has_terminal() {
  (: < /dev/tty) 2> /dev/null
}

ask_yes_no() {
  local reply
  has_terminal || return 1
  printf '%s [y/N] ' "$1" > /dev/tty
  read -r reply < /dev/tty || return 1
  case "$reply" in
    [yY] | [yY][eE][sS]) return 0 ;;
    *) return 1 ;;
  esac
}

confirm() {
  if [ "${SHAMAN_YES:-}" = 1 ]; then
    return 0
  fi
  ask_yes_no "$1"
}

# Enforces glibc >= min_major.min_minor on Linux and refuses musl/Alpine and
# unsupported C libraries before downloading anything.
check_linux_libc() {
  local arch=$1 min_major=$2 min_minor=$3 min_distros=$4
  local ldd_out ldd_first musl_ver getconf_out glibc_ver major minor

  ldd_out=$(ldd --version 2>&1 || true)
  ldd_first=$(printf '%s\n' "$ldd_out" | awk 'NR == 1 { line = $0 } END { print line }')

  if printf '%s\n' "$ldd_out" | grep -qi musl; then
    musl_ver=$(printf '%s\n' "$ldd_out" | awk '
      ver == "" && tolower($0) ~ /version/ {
        for (i = 1; i <= NF; i++) {
          if ($i ~ /^[0-9]+\.[0-9]+/) {
            ver = $i
            break
          }
        }
      }
      END { if (ver != "") print ver }
    ')
    if [ -n "$musl_ver" ]; then
      fail "musl Linux (detected musl $musl_ver, e.g. Alpine) is not supported. Shaman requires glibc >= $min_major.$min_minor on $arch ($min_distros)."
    fi
    fail "musl Linux (e.g. Alpine) is not supported. Shaman requires glibc >= $min_major.$min_minor on $arch ($min_distros)."
  fi

  glibc_ver=
  if command -v getconf > /dev/null 2>&1; then
    getconf_out=$(getconf GNU_LIBC_VERSION 2> /dev/null || true)
    glibc_ver=$(printf '%s\n' "$getconf_out" | awk '
      ver == "" && tolower($0) ~ /glibc/ {
        for (i = 1; i <= NF; i++) {
          tok = $i
          sub(/[^0-9.].*$/, "", tok)
          if (tok ~ /^[0-9]+\.[0-9]+(\.[0-9]+)?$/) {
            ver = tok
            break
          }
        }
      }
      END { if (ver != "") print ver }
    ')
  fi

  if [ -z "$glibc_ver" ] && printf '%s\n' "$ldd_first" | grep -qiE 'glibc|gnu libc'; then
    glibc_ver=$(printf '%s\n' "$ldd_first" | awk '
      {
        for (i = 1; i <= NF; i++) {
          tok = $i
          sub(/[^0-9.].*$/, "", tok)
          if (tok ~ /^[0-9]+\.[0-9]+(\.[0-9]+)?$/) {
            ver = tok
          }
        }
      }
      END { if (ver != "") print ver }
    ')
  fi

  if [ -z "$glibc_ver" ]; then
    if [ -n "$ldd_first" ]; then
      fail "Unsupported Linux C library (detected: $ldd_first). Shaman requires glibc >= $min_major.$min_minor on $arch ($min_distros)."
    fi
    fail "Could not detect the Linux glibc version (neither getconf GNU_LIBC_VERSION nor ldd --version reported glibc). Shaman requires glibc >= $min_major.$min_minor on $arch ($min_distros)."
  fi

  major=${glibc_ver%%.*}
  minor=${glibc_ver#*.}
  minor=${minor%%.*}
  if ! [[ "$major" =~ ^[0-9]+$ ]] || ! [[ "$minor" =~ ^[0-9]+$ ]]; then
    fail "Could not parse the detected glibc version '$glibc_ver'. Shaman requires glibc >= $min_major.$min_minor on $arch ($min_distros)."
  fi

  if [ "$major" -lt "$min_major" ] || { [ "$major" -eq "$min_major" ] && [ "$minor" -lt "$min_minor" ]; }; then
    fail "glibc $glibc_ver on $arch Linux is too old; Shaman requires glibc >= $min_major.$min_minor on $arch ($min_distros)."
  fi
}

detect_target() {
  local os arch supported
  supported='Shaman is built for x86_64 (glibc >= 2.34) and aarch64 (glibc >= 2.39) Linux and for Apple silicon macOS.'
  os=$(uname -s)
  arch=$(uname -m)
  case "$os" in
    Linux)
      case "$arch" in
        x86_64 | amd64)
          check_linux_libc x86_64 2 34 'e.g. Ubuntu 22.04+, Debian 12+, Fedora 35+'
          say x86_64-unknown-linux-gnu
          ;;
        aarch64 | arm64)
          check_linux_libc aarch64 2 39 'e.g. Ubuntu 24.04+, Debian 13+, Fedora 40+'
          say aarch64-unknown-linux-gnu
          ;;
        *) fail "$arch Linux is not supported. $supported" ;;
      esac
      ;;
    Darwin)
      # A shell running under Rosetta reports x86_64 on Apple silicon.
      if [ "$arch" = arm64 ] || [ "$(sysctl -n sysctl.proc_translated 2> /dev/null || true)" = 1 ]; then
        say aarch64-apple-darwin
      else
        fail "Intel macOS is not supported. $supported"
      fi
      ;;
    *) fail "$os is not supported. $supported" ;;
  esac
}

# The latest release's page redirects to the release's own, which names its tag.
latest_tag() {
  local location
  location=$(curl -fsSI -o /dev/null -w '%{redirect_url}' "$RELEASES/latest") || return 1
  printf '%s\n' "${location##*/}"
}

sha256() {
  if command -v sha256sum > /dev/null 2>&1; then
    sha256sum "$1" | awk '{ print $1 }'
  else
    shasum -a 256 "$1" | awk '{ print $1 }'
  fi
}

find_macos_app() {
  local dest=$1 system_apps=$2 user_apps=$3 target_link bundle
  if [ -L "$dest" ]; then
    target_link=$(readlink "$dest" || true)
    case "$target_link" in
      */Shaman.app/Contents/Helpers/shaman)
        bundle=${target_link%/Contents/Helpers/shaman}
        if [ -d "$bundle" ]; then
          say "$bundle"
          return 0
        fi
        ;;
    esac
  fi
  if [ -d "$system_apps/Shaman.app" ]; then
    say "$system_apps/Shaman.app"
    return 0
  fi
  if [ -d "$user_apps/Shaman.app" ]; then
    say "$user_apps/Shaman.app"
    return 0
  fi
  return 1
}

macos_app_pids() {
  local exe=$1 resolved_dir resolved_exe
  resolved_dir=$(cd "$(dirname "$exe")" 2> /dev/null && pwd -P) || return 0
  resolved_exe="$resolved_dir/$(basename "$exe")"
  ps -axo pid=,stat=,comm= | TARGET="$resolved_exe" RAW="$exe" awk '
    {
      pid = $1
      stat = $2
      if (substr(stat, 1, 1) == "Z") next
      sub(/^[[:space:]]*[0-9]+[[:space:]]+[^[:space:]]+[[:space:]]+/, "")
      if ($0 == ENVIRON["TARGET"] || $0 == ENVIRON["RAW"]) print pid
    }
  '
}

quit_macos_app() {
  local app_bundle=$1 exe=$2 pids pid attempt
  pids=$(macos_app_pids "$exe")
  [ -n "$pids" ] || return 0

  osascript -e 'on run argv' \
    -e 'if application (item 1 of argv) is running then' \
    -e 'tell application (item 1 of argv) to quit' \
    -e 'end if' \
    -e 'end run' "$app_bundle" > /dev/null 2>&1 || true

  attempt=0
  while [ "$attempt" -lt 50 ]; do
    pids=$(macos_app_pids "$exe")
    [ -n "$pids" ] || return 0
    sleep 0.1
    attempt=$((attempt + 1))
  done

  while IFS= read -r pid; do
    [ -n "$pid" ] || continue
    kill -TERM "$pid" 2> /dev/null || true
  done <<< "$pids"

  attempt=0
  while [ "$attempt" -lt 30 ]; do
    pids=$(macos_app_pids "$exe")
    [ -n "$pids" ] || return 0
    sleep 0.1
    attempt=$((attempt + 1))
  done

  return 1
}

linux_app_pids() {
  local exe=$1 resolved_dir resolved_exe proc_exe link pid
  resolved_dir=$(cd "$(dirname "$exe")" 2> /dev/null && pwd -P) || return 0
  resolved_exe="$resolved_dir/$(basename "$exe")"
  for proc_exe in /proc/[0-9]*/exe; do
    [ -L "$proc_exe" ] || continue
    link=$(readlink "$proc_exe" 2> /dev/null || true)
    link=${link% (deleted)}
    if [ "$link" = "$resolved_exe" ] || [ "$link" = "$exe" ]; then
      pid=${proc_exe#/proc/}
      pid=${pid%/exe}
      say "$pid"
    fi
  done
}

quit_linux_app() {
  local exe=$1 pids pid attempt
  pids=$(linux_app_pids "$exe")
  [ -n "$pids" ] || return 0

  while IFS= read -r pid; do
    [ -n "$pid" ] || continue
    kill -TERM "$pid" 2> /dev/null || true
  done <<< "$pids"

  attempt=0
  while [ "$attempt" -lt 50 ]; do
    pids=$(linux_app_pids "$exe")
    [ -n "$pids" ] || return 0
    sleep 0.1
    attempt=$((attempt + 1))
  done

  return 1
}

# Quotes and escapes an executable path for a Desktop Entry Exec= key when needed.
# Uses a character-by-character loop rather than awk gsub() so backslash counts are identical on BSD awk, mawk, and gawk.
format_desktop_exec() {
  awk '
    BEGIN {
      p = ARGV[1]
      ARGV[1] = ""
      out = ""
      need_quote = 0
      n = length(p)
      for (i = 1; i <= n; i++) {
        c = substr(p, i, 1)
        if (c ~ /[[:space:]\042\047\134><~|&;$*?#()\140]/) {
          need_quote = 1
        }
      }
      for (i = 1; i <= n; i++) {
        c = substr(p, i, 1)
        if (c == "%") {
          out = out "%%"
        } else if (need_quote && c == "\\") {
          out = out "\\\\\\\\"
        } else if (need_quote && c == "\"") {
          out = out "\\\\\""
        } else if (need_quote && c == "\140") {
          out = out "\\\\\140"
        } else if (need_quote && c == "$") {
          out = out "\\\\$"
        } else {
          out = out c
        }
      }
      if (need_quote) {
        printf "\"%s\"\n", out
      } else {
        printf "%s\n", out
      }
      exit
    }
  ' "$1"
}

write_desktop_entry() {
  local src=$1 dest=$2 exec_value=$3
  awk '
    BEGIN { exec_line = "Exec=" ARGV[1]; ARGV[1] = "" }
    /^Exec=/ { print exec_line; next }
    { print }
  ' "$exec_value" "$src" > "$dest"
}

# Asks before adding the install directory to PATH, and only when it is not already there.
ensure_on_path() {
  local dir=$1 rc line
  case ":$PATH:" in
    *":$dir:"*) return 0 ;;
  esac

  line="export PATH=\"$dir:\$PATH\""
  case "$(basename "${SHELL:-}")" in
    bash)
      if [ "$(uname -s)" = Darwin ]; then rc=$HOME/.bash_profile; else rc=$HOME/.bashrc; fi
      ;;
    zsh) rc=${ZDOTDIR:-$HOME}/.zshrc ;;
    fish)
      rc=${XDG_CONFIG_HOME:-$HOME/.config}/fish/conf.d/shaman.fish
      line="contains -- \"$dir\" \$PATH; or set -gx PATH \"$dir\" \$PATH"
      ;;
    *)
      say "$dir is not on your PATH. Add it to run shaman from anywhere."
      return 0
      ;;
  esac

  if [ -f "$rc" ] && grep -qF "$line" "$rc"; then
    say "$dir is already added to your PATH in $rc; open a new shell to pick it up."
  elif confirm "$dir is not on your PATH. Add it in $rc?"; then
    mkdir -p "$(dirname "$rc")"
    printf '\n%s\n' "$line" >> "$rc"
    say "Added $dir to your PATH in $rc; open a new shell to pick it up."
  else
    say "$dir is not on your PATH. To add it, put this line in $rc:"
    say "  $line"
  fi
}

main() {
  local target os install_dir dest desktop_dest tag file digest installed tmp actual
  local system_apps user_apps existing_app app_dir app_bundle xdg_data_home desktop_entry_dest
  local desktop_installed existing_install want_desktop shaman_cmd app_running server_running
  local extract_dir staged_app old_app pkg_dir abs_install_dir exec_value rel

  need curl
  need awk
  command -v sha256sum > /dev/null 2>&1 || need shasum

  target=$(detect_target)
  os=$(uname -s)
  install_dir=${SHAMAN_INSTALL_DIR:-$HOME/.local/bin}
  dest=$install_dir/shaman
  desktop_dest=$install_dir/shaman-desktop

  if [ -n "${SHAMAN_VERSION:-}" ]; then
    tag=$SHAMAN_VERSION
    curl -fsI -o /dev/null "$RELEASES/tag/$tag" || fail "Could not find the Shaman release $tag."
  else
    tag=$(latest_tag) || tag=
    [ -n "$tag" ] || fail "Could not read the latest Shaman release from GitHub."
  fi
  # The repository releases its Relay too, under tags of its own, never marked latest; anything but a Shaman
  # release tag here is not one this installs.
  if ! [[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    fail "The release $tag is not a Shaman release, which are tagged like v0.1.2. Set SHAMAN_VERSION to the Shaman release to install."
  fi

  if [ -n "${SHAMAN_DESKTOP:-}" ] && [ "$SHAMAN_DESKTOP" != 0 ] && [ "$SHAMAN_DESKTOP" != 1 ]; then
    fail "SHAMAN_DESKTOP must be 0 or 1, got '$SHAMAN_DESKTOP'."
  fi

  desktop_installed=false
  system_apps=${SHAMAN_APPLICATIONS_DIR:-/Applications}
  user_apps=$HOME/Applications
  app_dir=
  app_bundle=
  xdg_data_home=${XDG_DATA_HOME:-$HOME/.local/share}
  desktop_entry_dest=$xdg_data_home/applications/$APP_ID.desktop

  if [ "$os" = Darwin ]; then
    existing_app=$(find_macos_app "$dest" "$system_apps" "$user_apps" || true)
    if [ -n "$existing_app" ]; then
      desktop_installed=true
      app_bundle=$existing_app
      app_dir=$(dirname "$app_bundle")
    fi
  elif [ -x "$desktop_dest" ]; then
    desktop_installed=true
  fi

  shaman_cmd=
  if [ "$os" = Darwin ] && [ -n "$app_bundle" ] && [ -x "$app_bundle/Contents/Helpers/shaman" ]; then
    shaman_cmd="$app_bundle/Contents/Helpers/shaman"
  elif [ -x "$dest" ]; then
    shaman_cmd=$dest
  fi

  existing_install=false
  if [ -n "$shaman_cmd" ] || [ "$desktop_installed" = true ]; then
    existing_install=true
  fi

  installed=
  if [ -n "$shaman_cmd" ]; then
    installed=$("$shaman_cmd" --version 2> /dev/null | awk '{ print $2 }' || true)
  fi

  # Asked before the "already installed" return so re-running can add the desktop app to an existing install.
  # SHAMAN_YES does not answer this question.
  if [ "$desktop_installed" = true ]; then
    want_desktop=true
  elif [ "${SHAMAN_DESKTOP:-}" = 1 ]; then
    want_desktop=true
  elif [ "${SHAMAN_DESKTOP:-}" = 0 ]; then
    want_desktop=false
  elif ask_yes_no "Install the desktop app as well?"; then
    want_desktop=true
  else
    want_desktop=false
  fi

  if [ "$want_desktop" = false ]; then
    if [ -x "$dest" ] && [ "v$installed" = "$tag" ]; then
      say "Shaman $tag is already installed at $dest."
      ensure_on_path "$install_dir"
      return 0
    fi
  elif [ "$desktop_installed" = true ]; then
    if [ "$os" = Darwin ]; then
      if [ "v$installed" = "$tag" ] && [ -L "$dest" ] \
        && [ "$(readlink "$dest" || true)" = "$app_bundle/Contents/Helpers/shaman" ]; then
        say "Shaman $tag is already installed at $app_bundle."
        ensure_on_path "$install_dir"
        return 0
      fi
    elif [ -x "$dest" ] && [ "v$installed" = "$tag" ] && [ -f "$desktop_entry_dest" ]; then
      say "Shaman $tag is already installed at $install_dir."
      ensure_on_path "$install_dir"
      return 0
    fi
  fi

  if [ "$want_desktop" = true ] && [ "$os" = Darwin ]; then
    need ditto
    if [ "$desktop_installed" = false ]; then
      if [ -d "$system_apps" ] && [ -w "$system_apps" ]; then
        app_dir=$system_apps
      else
        app_dir=$user_apps
      fi
      app_bundle=$app_dir/Shaman.app
    elif [ ! -w "$app_dir" ]; then
      fail "Cannot write to $app_dir to upgrade $app_bundle."
    fi
  else
    need tar
  fi

  # Each release attaches its checksum beside each archive, so the archive is verified without GitHub's API.
  if [ "$want_desktop" = true ]; then
    if [ "$os" = Darwin ]; then
      file=shaman-desktop-$tag-$target.zip
    else
      file=shaman-desktop-$tag-$target.tar.gz
    fi
    if ! digest=$(curl -fsL "$RELEASES/download/$tag/$file.sha256" | awk '{ print $1; exit }'); then
      if [ "$desktop_installed" = true ]; then
        fail "Shaman $tag has no desktop app build for $target, or publishes no checksum for it. Because the desktop app is installed, nothing was upgraded so ${installed:+v}${installed:-the installed version} stays installed."
      fi
      fail "Shaman $tag has no desktop app build for $target, or publishes no checksum for it, so it cannot be verified."
    fi
  else
    file=shaman-$tag-$target.tar.gz
    digest=$(curl -fsL "$RELEASES/download/$tag/$file.sha256" | awk '{ print $1; exit }') \
      || fail "Shaman $tag has no build for $target, or publishes no checksum for it, so it cannot be verified."
  fi
  if ! [[ "$digest" =~ ^[0-9a-f]{64}$ ]]; then
    fail "The published checksum for $file is not a SHA-256 digest, so it cannot be verified."
  fi

  # Asked before anything is downloaded, and acted on only once the new binary is verified.
  app_running=false
  if [ "$desktop_installed" = true ]; then
    if [ "$os" = Darwin ]; then
      if [ -n "$(macos_app_pids "$app_bundle/Contents/MacOS/shaman-desktop")" ]; then
        app_running=true
      fi
    elif [ -n "$(linux_app_pids "$desktop_dest")" ]; then
      app_running=true
    fi
  fi

  server_running=false
  if [ -n "$shaman_cmd" ] && "$shaman_cmd" server status > /dev/null 2>&1; then
    server_running=true
  fi

  if [ "$app_running" = true ] || [ "$server_running" = true ]; then
    if ! confirm "Shaman is running. Stopping it will interrupt any work in progress. Stop it and continue?"; then
      if [ "${SHAMAN_YES:-}" != 1 ] && ! has_terminal; then
        if [ "$app_running" = true ]; then
          fail "Shaman is running and there is no terminal to ask on. Close it and run 'shaman server stop', or set SHAMAN_YES=1, and try again."
        fi
        fail "Shaman is running and there is no terminal to ask on. Stop it with 'shaman server stop', or set SHAMAN_YES=1, and try again."
      fi
      fail "Shaman is still running, so ${installed:+v}${installed:-the installed version} stays installed."
    fi
  fi

  tmp=$(mktemp -d)
  _INSTALL_TMP=$tmp
  trap cleanup EXIT

  say "Downloading Shaman $tag for $target"
  curl -fsSL -o "$tmp/$file" "$RELEASES/download/$tag/$file" || fail "Could not download $file."

  actual=$(sha256 "$tmp/$file")
  if [ "$actual" != "$digest" ]; then
    fail "$file does not match its published checksum (expected $digest, got $actual)."
  fi

  if [ "$want_desktop" = true ] && [ "$os" = Darwin ]; then
    extract_dir="$tmp/unpacked"
    mkdir -p "$extract_dir"
    ditto -x -k --noqtn "$tmp/$file" "$extract_dir" \
      || fail "Could not unpack $file."
    [ -d "$extract_dir/Shaman.app" ] || fail "$file does not contain Shaman.app."
    [ -f "$extract_dir/Shaman.app/Contents/Helpers/shaman" ] \
      || fail "$file does not contain Shaman.app/Contents/Helpers/shaman."
  else
    tar -xzf "$tmp/$file" -C "$tmp"
  fi

  # Quit the desktop app before stopping the Server so the window closes cleanly first.
  if [ "$app_running" = true ]; then
    say "Closing Shaman"
    if [ "$os" = Darwin ]; then
      quit_macos_app "$app_bundle" "$app_bundle/Contents/MacOS/shaman-desktop" \
        || fail "Could not close Shaman; ${installed:+v}${installed:-the installed version} stays installed."
    else
      quit_linux_app "$desktop_dest" \
        || fail "Could not close Shaman; ${installed:+v}${installed:-the installed version} stays installed."
    fi
  fi

  if [ "$server_running" = true ] \
    || { [ "$app_running" = true ] && [ -n "$shaman_cmd" ] && "$shaman_cmd" server status > /dev/null 2>&1; }; then
    say "Stopping Shaman"
    "$shaman_cmd" server stop > /dev/null \
      || fail "Could not stop Shaman; ${installed:+v}${installed:-the installed version} stays installed."
  fi

  if [ "$want_desktop" = false ]; then
    # Staged beside the destination so the rename that replaces the old binary is atomic.
    mkdir -p "$install_dir"
    cp "$tmp/shaman-$tag-$target/shaman" "$install_dir/.shaman.$$"
    chmod 755 "$install_dir/.shaman.$$"
    mv -f "$install_dir/.shaman.$$" "$dest"
    say "Installed Shaman $tag to $dest"
  elif [ "$os" = Darwin ]; then
    mkdir -p "$app_dir"
    app_dir=$(cd "$app_dir" && pwd)
    app_bundle="$app_dir/Shaman.app"
    staged_app="$app_dir/.Shaman.app.$$"
    old_app="$app_dir/.Shaman.app.old.$$"
    rm -rf "$staged_app" "$old_app"
    if ! ditto "$extract_dir/Shaman.app" "$staged_app"; then
      rm -rf "$staged_app"
      fail "Could not copy Shaman.app to $app_dir."
    fi
    if [ -d "$app_bundle" ]; then
      mv "$app_bundle" "$old_app"
      if ! mv "$staged_app" "$app_bundle"; then
        mv "$old_app" "$app_bundle" 2> /dev/null || true
        rm -rf "$staged_app"
        fail "Could not replace $app_bundle."
      fi
      rm -rf "$old_app"
    else
      mv "$staged_app" "$app_bundle"
    fi
    touch "$app_bundle"

    mkdir -p "$install_dir"
    ln -s "$app_bundle/Contents/Helpers/shaman" "$install_dir/.shaman.$$"
    mv -f "$install_dir/.shaman.$$" "$dest"
    say "Installed Shaman $tag to $app_bundle"
  else
    pkg_dir="$tmp/shaman-desktop-$tag-$target"
    mkdir -p "$install_dir"
    abs_install_dir=$(cd "$install_dir" && pwd)

    cp "$pkg_dir/shaman" "$install_dir/.shaman.$$"
    chmod 755 "$install_dir/.shaman.$$"
    mv -f "$install_dir/.shaman.$$" "$dest"

    cp "$pkg_dir/shaman-desktop" "$install_dir/.shaman-desktop.$$"
    chmod 755 "$install_dir/.shaman-desktop.$$"
    mv -f "$install_dir/.shaman-desktop.$$" "$desktop_dest"

    exec_value=$(format_desktop_exec "$abs_install_dir/shaman-desktop")
    mkdir -p "$xdg_data_home/applications"
    write_desktop_entry \
      "$pkg_dir/share/applications/$APP_ID.desktop" \
      "$xdg_data_home/applications/.$APP_ID.desktop.$$" \
      "$exec_value"
    chmod 644 "$xdg_data_home/applications/.$APP_ID.desktop.$$"
    mv -f "$xdg_data_home/applications/.$APP_ID.desktop.$$" "$desktop_entry_dest"

    for rel in \
      "scalable/apps/$APP_ID.svg" \
      "48x48/apps/$APP_ID.png" \
      "256x256/apps/$APP_ID.png"
    do
      mkdir -p "$xdg_data_home/icons/hicolor/$(dirname "$rel")"
      cp "$pkg_dir/share/icons/hicolor/$rel" "$xdg_data_home/icons/hicolor/$rel.$$"
      chmod 644 "$xdg_data_home/icons/hicolor/$rel.$$"
      mv -f "$xdg_data_home/icons/hicolor/$rel.$$" "$xdg_data_home/icons/hicolor/$rel"
    done

    if command -v update-desktop-database > /dev/null 2>&1; then
      update-desktop-database "$xdg_data_home/applications" 2> /dev/null || true
    fi
    if command -v gtk-update-icon-cache > /dev/null 2>&1 \
      && [ -f "$xdg_data_home/icons/hicolor/index.theme" ]; then
      gtk-update-icon-cache -q -t "$xdg_data_home/icons/hicolor" 2> /dev/null || true
    fi

    say "Installed Shaman $tag to $install_dir"
  fi

  if [ "$app_running" = true ]; then
    say "Shaman was closed for the upgrade. Open Shaman again when you are ready."
  fi

  if [ "$existing_install" = true ] \
    && [ -z "${SHAMAN_VERSION:-}" ] \
    && { [ "$want_desktop" = false ] || [ "$desktop_installed" = true ]; }; then
    say "Tip: next time you can also run 'shaman update'."
  fi

  ensure_on_path "$install_dir"
}

# Run only once the whole script has arrived, so a cut-off download does nothing.
main "$@"
