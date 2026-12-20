# pkg-tui

[日本語](README.md) | English

A lightweight TUI front end for pacman and the AUR.

![Searching repos and the AUR](docs/search-en.png)

- **Search**: official repos filter on every keystroke; the AUR is queried when you stop typing
- **Installed packages**: filter by explicit / foreign (AUR) / orphans, sort by size
- **Update check**: no root needed. Like `checkupdates`, it syncs a private copy of the databases, and checks the AUR at the same time
- **AUR file viewer**: the PKGBUILD plus every other file, such as patches and the `.install` scripts that run as root (highlighted in yellow). Invisible and bidirectional control characters are shown as e.g. `<U+202E>`

![Viewing an install script](docs/install-en.png)

Repo packages are installed directly with `sudo pacman -S`, AUR packages with yay or paru. If you mark both, repo packages go first, and a failure stops the rest. Removal and full upgrades use yay / paru (or `sudo pacman` without them). Everything runs in the foreground, and those tools ask for confirmation.

## Build

    git clone https://github.com/gloomydog/pkg-tui
    cd pkg-tui
    cargo build --release
    install -Dm755 target/release/pkg-tui ~/.local/bin/pkg-tui

Building needs `rust` and `pkgconf`. At run time it only needs pacman and its own dependencies (libalpm, libcurl, libarchive), plus yay or paru to install from the AUR.

It links against libalpm, so rebuild it when a major pacman update changes the soname.

## Keys

| Key | Action |
|---|---|
| `1` `2` `3` / `Tab` | Search / installed / updates |
| `/` | Type a query (`Enter` or `Esc` returns to the list) |
| `j` `k` `g` `G` `^d` `^u` | Move |
| `J` `K` | Scroll the details |
| `Space` | Mark several packages |
| `i` / `x` / `u` | Install / remove (`-Rs`) / full upgrade (`-Syu`) |
| `p` `Enter` | Show AUR files (`Tab` switches between them) |
| `R` | Check for updates again |
| `f` / `s` | Filter / sort order (installed packages) |
| `L` | Switch between Japanese and English |
| `?` / `q` | Help / quit |

The UI starts in Japanese: press `Esc`, then `L`, for English. The choice is saved in `~/.config/pkg-tui/lang`.

Set `PKG_TUI_HELPER=paru` to choose the helper yourself.

## Source layout

| File | Purpose |
|---|---|
| `src/main.rs` | Event loop, running external commands |
| `src/app.rs` | State and key handling (no I/O) |
| `src/ui.rs` | Drawing |
| `src/pac.rs` | libalpm: local database, update check |
| `src/syncdb.rs` | Fast sync database reader, cached in `~/.cache/pkg-tui` |
| `src/aur.rs` | AUR RPC and package files |
| `src/code.rs` | Sanitising and highlighting AUR files |
| `src/archive.rs` | libarchive bindings |
| `src/lang.rs` | UI language |
| `src/helper.rs` | Building yay / paru / pacman commands |

## Limitations

- The viewer and yay download the files separately, and they could change in between. Check yay's diff as well
- AUR dependencies are installed along with a package, but you only see the files of the one you selected
- The update check sends the names of your foreign packages to the AUR (as yay does)
- VCS packages such as `-git` only show as updates when their version in the AUR increases
- The update check does not list packages that replace others (`u` still handles them)
- The viewer does not cover what `source=` downloads at build time, and cuts files off after 1 MiB
