<p align="center"><img src="assets/icon.png" width="96" alt="orgen icon"></p>

# orgen

A small, fast desktop app for generating **images, speech and video** with any model on
[OpenRouter](https://openrouter.ai). Written in Rust with [FLTK](https://www.fltk.org):
one ~3 MB executable, ~20 MB of RAM, drawn entirely on the CPU (no GPU or OpenGL needed).
Runs on Windows, Linux and macOS.

## Features

- **Image, audio (text-to-speech) and video** generation from one window
- **Input images** for models that take them: reference images for image editing,
  first / last frame for image-to-video, voice samples for voice cloning
- **Every OpenRouter model** for each type, with instant search by id or name
- **Per-model options** built automatically from what each model supports
  (resolution, aspect ratio, duration, quality, voice, seed, ...)
- **Prices** shown for the selected model, plus an **estimated total** for video
  based on the duration and resolution you choose
- **Credits left** on your OpenRouter account, refreshed after every generation
- Images preview in the window; audio and video open in your default player
- Model lists cached on disk, so they appear instantly
- Choose where generated files are saved

## Download

Grab the latest build for your system from the
[Releases page](https://github.com/tedlaz/orgen/releases):

| System | File |
|---|---|
| Windows (x64) | `orgen-<version>-windows-x64.zip` |
| Linux (x64) | `orgen-<version>-linux-x64.tar.gz` |
| macOS (Apple Silicon) | `orgen-<version>-macos-arm64.tar.gz` |

Unpack it and run `orgen`.

**macOS:** the build is not signed by Apple, so the first launch is blocked.
Right-click the file and choose **Open**, or run `xattr -d com.apple.quarantine orgen` once.

## Usage

1. On first start, paste your OpenRouter API key
   (create one at [openrouter.ai/keys](https://openrouter.ai/keys)) and pick an output folder.
2. Choose **Image**, **Audio** or **Video**, search for a model and select it.
3. Write a prompt, adjust the options if you like, and press **Generate**.

Video generation runs in the background on OpenRouter and can take a few minutes;
the status line shows progress.

Settings (API key, output folder) and the model cache are stored in
`%APPDATA%\orgen` on Windows and `~/.config/orgen` on Linux and macOS.
The API key is kept as plain text there, readable only by your user on Linux and macOS.

## Build from source

You need [Rust](https://rustup.rs) (stable).

```sh
cargo build --release
# binary: target/release/orgen (orgen.exe on Windows)
```

- **Windows:** the Windows SDK resource compiler (`rc.exe`, installed with the MSVC build tools)
  is used to embed the app icon.
- **Linux:** install the X11/Wayland development libraries first, for example on Debian/Ubuntu:

  ```sh
  sudo apt-get install libx11-dev libxext-dev libxft-dev libxinerama-dev libxcursor-dev \
    libxrender-dev libxfixes-dev libpango1.0-dev libcairo2-dev libgl1-mesa-dev \
    libglu1-mesa-dev libwayland-dev wayland-protocols libxkbcommon-dev libdbus-1-dev
  ```

## Releases

Pushing a tag that starts with `v` builds Windows, Linux and macOS binaries with GitHub
Actions and publishes them on the Releases page:

```sh
git tag v0.2.0
git push origin v0.2.0
```

## License

[MIT](LICENSE)
