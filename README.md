# Gradebar

Gradebar reads StudentVUE grades in Alacritty. Waybar cycles through course grades for the selected period every five seconds in a fixed-width slot. Hover over it to see the full grade summary. Click it or run `gradebar` to open the terminal dashboard.

| Key | Action |
| --- | --- |
| S | Sign in with the district's StudentVUE URL and student credentials |
| ↑ / ↓ | Select a course or scroll a list |
| Enter / Esc | Open the course detail or go back |
| T | View the grading periods the district exposes |
| C | Compare the displayed grading period with another period |
| H | View grade changes recorded on this computer for the selected course and period |
| F | Calculate the score needed on a weighted final or try a practice score |
| R | Refresh the displayed period |
| U | Refresh all available periods |
| A | Toggle automatic refresh |
| P | Open the district portal |
| ? | Show shortcuts |
| Q | Quit |

Course details show the anonymous share of students by letter grade when StudentVUE's web Grade Book publishes a class chart for that course and period. The category breakdown and assignment scores are also in the course view. Gradebar downloads a period when you first open it and keeps a local copy. The period you select with **T** stays selected when you reopen Gradebar and supplies the grades in Waybar. Press **R** to refresh the selected period. `gradebar sync` refreshes the district's current period. Grade history starts with the first locally cached grade and records changes on refresh.

Automatic refresh checks all periods listed by the district shortly after desktop sign-in, after signing in to Gradebar, and every two hours. Press **A** to pause or resume it. Gradebar remembers the toggle and your selected period. Press **U** to refresh all periods at any time.

`gradebar login`, `gradebar sync`, `gradebar show`, `gradebar portal`, and `gradebar logout` run those actions directly. Use `gradebar sync-all` to refresh all periods. `gradebar bar` prints the cached summary as Waybar JSON. Gradebar keeps the previous snapshot when a refresh fails.

Gradebar uses StudentVUE JSON sign-in with HTTP Basic credentials and a Bearer token for the gradebook request. It tries legacy SOAP when the JSON endpoint is unavailable and uses the district web sign-in when the mobile services are unavailable or require an official app update. A rejected saved password pauses refreshes until you sign in again. District SSO, MFA, or required acknowledgements may need the browser. The password is stored separately in GNOME Keyring. Grades, the username, and the district URL are cached in `$XDG_DATA_HOME/gradebar` or `~/.local/share/gradebar`.

## Install

Build with a stable Rust toolchain and a C compiler. At runtime, Gradebar uses secret-tool and a running Secret Service keyring. On Arch Linux, libsecret provides secret-tool.

```sh
cargo build --release --locked
install -Dm755 target/release/gradebar "$HOME/.local/bin/gradebar"
```

From the checkout, `./gradebar` also runs the release build. The Rust app reads the existing Gradebar cache and keyring entries.

### Waybar

Add "custom/gradebar" to one of your Waybar module lists and add the module below. The module streams the selected period's grades from one process, with a new display every five seconds. Click it to open Alacritty.

```jsonc
"custom/gradebar": {
  "exec": "exec \"$HOME/.local/bin/gradebar\" bar --watch",
  "return-type": "json",
  "restart-interval": 5,
  "exec-on-event": false,
  "min-length": 18,
  "max-length": 18,
  "on-click": "alacritty --class gradebar --title Gradebar -e \"$HOME/.local/bin/gradebar\""
}
```

### Automatic refresh

Install the bundled user timer after linking the executable. Gradebar's A toggle controls whether the timer fetches new grades.

```sh
mkdir -p "$HOME/.config/systemd/user"
cp systemd/gradebar-refresh.{service,timer} "$HOME/.config/systemd/user/"
systemctl --user daemon-reload
systemctl --user enable --now gradebar-refresh.timer
```

Authentication references

- [Finals by RiGreenstein](https://github.com/RiGreenstein/finals)
- [StudentVUE JSON API documentation](https://github.com/StudentVue/docs/blob/master/JSON-API.md)
- [StudentVUE legacy SOAP API documentation](https://github.com/StudentVue/docs/blob/master/SOAP-API.md)
