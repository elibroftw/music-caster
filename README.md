
<p align="center"><img src="https://user-images.githubusercontent.com/21298211/171323258-5818355a-2c55-444b-8d0d-b0e3feee36e4.png" /> </>

[![GitHub Releases](https://img.shields.io/github/downloads/elibroftw/music-caster/latest/total?color=blue&label=github%20downloads%40latest&style=for-the-badge)](https://github.com/elibroftw/music-caster/releases/latest)
[![Source Forge](https://img.shields.io/sourceforge/dt/music-caster?color=orange&label=SourceForge%20downloads&style=for-the-badge)](https://sourceforge.net/projects/music-caster/)

Music Caster is a modern music player with the ability to cast audio files, system audio, and URLs to Google Chromecasts, Google Home/Nest Minis, etc.

Display languages: English, German, Spanish, French, Italian, Dutch, Russian\*, and Ukrainian\*

[Screenshots](https://elijahlopez.ca/music-caster/)

### Donate or Translate

- monero:84PR6SkYd5zaFLKDjAFrQfbaAg2c7SV3q3XDZ15QCpEZUggrN4YzY7n8m9XC3deXjo41yWHTm1LrsUpPTYGnRQbD9Cwp8En
- [PayPal](https://www.paypal.me/elibroftw)
- [Translate](https://github.com/elibroftw/music-caster/issues/12#issuecomment-808658776) Music Caster to other languages

## Install

### [Windows Download x64 and ARM64 MSI](https://github.com/elibroftw/music-caster/releases/latest)

- If you are unsure, just install the x64 MSI or bootstrapper
  - This is because x64 binaries run _emulated_ on ARM64, but ARM64 binaries do not run on x64!
- **IMPORTANT INFORMATION:** The icon will be in the tray initially, so you will need to move it to the taskbar
- Command line installation: `winget install "Music Caster"`
  - If Music Caster is auto-removed, open "Virus & threat protection", then "protection history," and restore all files related to Music Caster

### Linux

Not maintained, but I did get it to work on Ubuntu once. Music Caster is not straight forward to package, so you can invoke a sudo-free [install script](linux_install.sh).

```bash
mkdir -p ~/bin && git clone --depth 1 https://github.com/elibroftw/music-caster.git ~/bin/music-caster
cd ~/bin/music-caster
./linux_install.sh # use sudo for non-interactive install in case a dependency needs to be installed
```

## Demo

<a href="https://www.youtube.com/watch?v=5xwHkLPgvtQ" title="Music Caster Video Demo">
  <p align="center">
    <img width=75% src="https://img.youtube.com/vi/5xwHkLPgvtQ/maxresdefault.jpg" alt="Music Caster Video Demo Thumbnail"/>
  </p>
</a>

## Limitations

- Chromecasts only support the AAC version of WMA files
- Emojis might not work well. There's always settings.json + WEB GUI though
- [Road Map](https://github.com/elibroftw/music-caster/projects/1)

## Power User Features

- Global media hot-keys are supported
- Web GUI (QR code in Settings window)
- [Command Line Arguments](https://github.com/elibroftw/music-caster/wiki/Command-Line-Arguments)

Here are Music Caster specific keyboard shortcuts aside from the global media hot-keys.

| **Shortcut**     | **Window** | **Behaviour**                    |
|------------------|------------|----------------------------------|
| Ctrl + Shift + Q | Main       | Exit Program                     |
| Ctrl + J         | Main       | Toggle light / dark theme        |
| Scroll           | Main       | Volume and Progress Bar          |
| ⬆ / D           | Main       | Increase Volume by 5%            |
| ⬇ / A           | Main       | Decrease Volume by 5%            |
| #                | Main       | Set Volume to # * 10%            |
| K                | Main       | Pause / Resume / Start Playing   |
| Shift + N        | Main       | Next Track                       |
| Shift + P / B    | Main       | Previous Track                   |
| J                | Main       | Rewind 5 seconds                 |
| L                | Main       | Fast-forward 5 seconds           |
| Ctrl + R         | Main       | Cycle Repeat                     |
| Ctrl + M         | Main       | Mute                             |
| Ctrl + 1         | Main       | Go to the Queue tab              |
| Ctrl + 2         | Main       | Stream a URL                     |
| Ctrl + 3         | Main       | Go to the Music Library tab      |
| Ctrl + 5         | Main       | Sleep Timer                      |
| Ctrl + 7         | Main       | Settings                         |

### Editing `settings.json`

- I do not recommend editing unless you know what you are doing
- Music Caster will detect changes within 10 seconds of editing `settings.json`
- Some settings values are hidden from the GUI for good reason

### Experimental Tauri player

The desktop app starts the Python daemon by default. To try the in-process Rust
player, set `"experimental_features": true` in the app's existing `settings.json`
and restart Music Caster. Set it to `false` to return to Python. See the
[migration notes](app/src-tauri/daemon/README.md) for optional codecs, source
support, Cast limitations and verification steps.

## Data Collection / Privacy Policy

Below is the reasonable data that is collected when errors are encountered. I'm sure other programs collect
way more than necessary.

```python
# in handle_exception,
payload = {'VERSION': VERSION, 'FATAL': restart_program, 'EXCEPTION TYPE': exc_type.__name__,
           'LINE': exc_tb.tb_lineno, 'TRACEBACK': trace_back_msg, 'LOG': log_lines,
           'MQ[0]': playing_uri, 'PLAYING_STATUS': str(playing_status), 'DEVICE': device,
           'CWD': os.getcwd(), 'PORTABLE': not os.path.exists(UNINSTALLER),
           'MAC': hashlib.md5(get_mac().encode()).hexdigest(), 'OS': platform.platform(), 'TIME': current_time}
```

In addition, I collect MD5 hashed MAC addresses and IP addresses in a Google Excel Sheet.
Only I have access to this data, I will NEVER give it to anyone else. Will stop collecting analytics once I stop caring about the number of users.

- Hashed MAC so that I know how many users without knowing the actual MAC addresses
- IP because I can map out the IPs to a visual map to see where my users are located

[Developer Guide](https://github.com/elibroftw/music-caster/wiki/Developer-Guide)

### Linux Build Guide

- Define correct PY variable (requires rebuilding the image)
- Obtain the mc-builder Image
  - Option A: `docker pull elibroftw/mc-builder`
  - Option B: `docker build . -t elibroftw/mc-builder`
    - Remember to have Docker desktop/daemon running already
- Build source code using: `docker run --rm --volume .:/var/music-caster elibroftw/mc-builder`

### Virtualenv

You need to use the free threading version (python3.14).

```sh
python3.14 -m venv .venv
.venv\Scripts\activate     # Windows
source .venv/bin/activate  # Non-Windows
```

### Resources

- [Generate sound waves for any audio file](https://gist.github.com/elibroftw/0fc6ed102dbe3f99863829a7e989dcc2)
- [Tauri (JS)](https://tauri.app/docs/api/js/)
- [Tauri (Rust)](https://docs.rs/tauri/)
- [React Icons](https://react-icons.github.io/react-icons)
- [Mantine Docs](https://mantine.dev/pages/basics/)
  - Styling (X.module.css`)
    - `import classes from './TitleBar.module.css';`
    - `className={classes.myClass}`
    - Use `@mixin light` for normal classes and `@mixin light-root` on `:root` or `html`
- [Mantine Default Theme](https://github.com/mantinedev/mantine/blob/master/src/mantine-styles/src/theme/default-theme.ts)
- [react-18next Trans Component](https://react.i18next.com/latest/trans-component)
- [VS Code](https://code.visualstudio.com/) + [Tauri Extension](https://marketplace.visualstudio.com/items?itemName=tauri-apps.tauri-vscode) + [rust-analyzer Extension](https://marketplace.visualstudio.com/items?itemName=rust-lang.rust-analyzer)

### App Icons

```sh
pnpm tauri icon path\to\image.ext --output .\src-tauri\icons\
```

This will overwrite images in .\src-tauri\icons so ensure you are using `git`

### System Tray Creating Ico Files

This only applies when your source icon is not an ico.
I suggest keeping source images in the `git` repo.

```sh
pnpm tauri icon .\src-tauri\icons\SystemTray1.png --output .\src-tauri\icons\SystemTray1
```

After running this, simply rename the ico file in the new directory and move it one level up.
All `.\src-tauri\icons\SystemTray*\` directories are ignored in [`.gitignore`](./.gitignore)

### Implementing Auto-Update

[Watch Tauri Part 10](https://youtu.be/ZXjlZBisYPQ)

These sample projects/code are licensed under [CC0 1.0](https://creativecommons.org/publicdomain/zero/1.0/) so you
do not need to worry about violating copyright. The backends can convert a GitHub releases API response
into a Tauri-Updater friendly JSON response with a 5 minute cache and room for custom logic.

If you are using private repositories, you will need an API key from GitHub otherwise you will get 403ed.

- [Python Flask sample code](https://github.com/elibroftw/website/blob/master/blueprints/tauri_releases.py)
- [Rust Rocket sample code](https://github.com/elibroftw/rust-backend-tutorials/blob/master/src/tauri_releases.rs)

There are notes in the code for where to place custom version and platform checking logic. An example of custom logic is if you want to return the latest version only for certain app versions and another version for older app versions.

To test if auto-update works, in your `tauri.conf.json` file, add a localhost url like "http://[::1]:5001/tauri-releases/google-keep-desktop/{{target}}/{{current_version}}" to the start of the endpoints array. Your app version MUST be lower than the latest available version since the Tauri updater will perform a version check on any valid json response.

### Calling Rust from the Frontend

```rs
#[tauri::command]
fn command1(window: tauri::Window) {
  println!("I was invoked from JS!");
}

#[tauri::command]
fn command2(arg: String) -> String {
  println!("I was invoked from JS!");
  return "hi frontend".into();
}

tauri::Builder::default()
  // ...
  .invoke_handler(tauri::generate_handler![command1, command2])
  // ...
```

```js
import { invoke } from '@tauri-apps/api/tauri'
// or const invoke = window.__TAURI_INTERNALS__.invoke
// in an async function...
await invoke('command1');
await invoke('command2', {arg: 'two'}).then(msg => console.log(msg));
// ...
```

### How to Upgrade Mantine?

```sh
pnpm upgrade --pattern *mantine*
```

### Playing Audio and Video

> If your app plays audio/video you need to enable tauri.conf.json > tauri > bundle > appimage > bundleMediaFramework. This will increase the size of the AppImage bundle to include additional gstreamer files needed for media playback. This flag is currently only supported on Ubuntu build systems.

## Upgrading Python Version

Update the version found in the following files

- .github/workflows/build.yml
- Dockerfile
- README#virtualenv
- linux_install.sh
- scripts/debian-install.sh

1. Next, in a another directory clone PyInstaller like so: `git clone git@github.com:pyinstaller/pyinstaller.git`
2. We need to [build the bootloader](https://pyinstaller.org/en/stable/bootloader-building.html) ourselves to avoid being flagged by Anti Virus.
3. Run `py -m build` (not in the bootloader directory)
4. Compile [pyaudio_portaudio](https://github.com/elibroftw/pyaudio_portaudio)
5. After this, we need to update the requirements-dev.txt.
6. Create venv

From here, you can test the app in the newer version of Python (need to initialize a new virtualenv)

Lastly, build the app and submit it to Microsoft for false positive. I'm not sure when I'll buy a cert to ensure we don't encounter this again.

## Tauri Guide

The Tauri version of the app is in `app`. The goal is very simple.

First, we are going to make Music Caster a daemon. This means we can use Tauri for UI code, and then interact with the daemon.

### Incremental Daemon Builds

`.\build.cmd --skip-tests --no-install --skip-deps`

## Windows ARM64 Installer

`pnpm tauri build --target aarch64-pc-windows-msvc`
