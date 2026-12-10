**English** | [日本語](README.ja.md)

# Video Player Extension (mpv)

Extends video playback in the viewer with [mpv](https://mpv.io/). It plays videos that WhiteCanvas cannot play by itself (wmv, flv, avi, and others) as they are, and makes old low-resolution videos sharper with GPU super resolution or upscalers (shaders). Neither converts your files.

## What it does

- Plays formats the built-in player cannot decode, right inside the viewer
- Keeps the viewer's own controls: the seek bar, play and pause, volume, loop, and keyboard shortcuts work as usual
- Can play every video with mpv instead of only the unsupported ones
- Enlarges videos smaller than the screen to the screen height while making them sharper, using GPU super resolution (NVIDIA RTX Video Super Resolution / Intel Video Super Resolution), in real time
- Makes anime and drawings noticeably sharper with upscalers (Anime4K, ArtCNN, or mpv shaders you add yourself), in real time

## How to use

1. Install and enable the extension.
2. Open a video in the viewer. If the built-in player cannot play it, mpv takes over automatically.

Without this extension, the viewer shows a message that the format cannot be played, with a button to open the file in an external app.

## Settings

Settings → Extension → Video Player Extension (mpv).

| Setting | What it does | Default |
|---|---|---|
| Videos played with mpv | "Only formats the app cannot play" uses the built-in player as usual and sends only the videos it fails to play to mpv. "All videos" plays everything with mpv. | Only formats the app cannot play |
| Decode on the GPU | Turn off to decode on the CPU only. Try this if the picture is corrupted. | On |
| Super resolution (upscaling) | When on, enlarges the video to the screen height (up to 4×) with the GPU video processor while making it sharper. While playing, you can also switch it with the button on the viewer video bar, which changes this setting too. | Off |
| Super resolution method | Choose NVIDIA (RTX Video Super Resolution) or Intel (Video Super Resolution) to match your GPU. | NVIDIA |
| Upscaler | When on, enlarges the video with GPU shaders while making it sharper. While playing, you can also switch it with the button on the viewer video bar, which changes this setting too. | Off |
| Upscaler to use | Choose from Anime4K (HQ), Anime4K (Fast), ArtCNN, and shaders you added with "Browse…". See "Using your own shaders" below. | Anime4K (HQ) |

## About super resolution

- **NVIDIA**: GeForce RTX 20 series or later. Turn on "Super Resolution" in NVIDIA App > System > Video (in older drivers, NVIDIA Control Panel > "Adjust video image settings" > "RTX Video Enhancement"). Quality 4 makes it a little stronger. Without it, the video is enlarged normally.
- **Intel**: Needs an Intel GPU and driver that support Video Super Resolution.
- **It only applies to videos played with mpv.** With the default "Only formats the app cannot play", ordinary mp4 files are played by the built-in player and are not upscaled. To use it for mp4 files too, set "Videos played with mpv" to "All videos".
- Videos as tall as the screen or taller (for example a 4K video on a 4K screen) are not upscaled.
- Unlike DLSS in games, it has no motion information, so expect sharper edges and less compression noise rather than a dramatic change. Some videos barely change.
- If super resolution cannot be used (for example the GPU does not support it), the video keeps playing without it.
- While mpv is playing, a sparkle button appears on the right of the viewer video bar. It switches super resolution without stopping playback (the picture may glitch for a moment) and saves the setting.

## About the upscaler

- mpv shaders (small programs that run on the GPU) enlarge the video while cleaning up edges and lines. The effect is clearer than super resolution, especially on anime and drawings, at the cost of more GPU load.
- Included with this extension (all MIT licensed, for anime and drawings):
  - **Anime4K (HQ)**: the combination recommended by the [Anime4K](https://github.com/bloc97/Anime4K) author (Mode A). For RTX 30 series or better
  - **Anime4K (Fast)**: a lighter version of the same combination, for when HQ is too heavy
  - **ArtCNN**: C4F16 from [ArtCNN](https://github.com/Artoriuz/ArtCNN)
- With super resolution also on, the shaders run after super resolution has enlarged the video. Both are upscalers, so combining them adds GPU load without much extra effect. One of them is usually enough (this one for anime and drawings, super resolution for live action).
- Like super resolution, it only applies to videos played with mpv.
- While mpv is playing, a magic wand button appears on the viewer video bar. It switches the upscaler without stopping playback and saves the setting.
- The first time a shader is used, it is converted for the GPU, so the picture takes a moment to appear (about 20 seconds for ArtCNN). The converted shaders are kept in `ext-data/player-mpv/shader-cache/` in your profile, so later plays start right away.

### Using your own shaders

You can add any mpv shaders you like, for example ones made for live-action video.

1. In Settings → Extension → Video Player Extension (mpv), press "Browse…" next to "Upscaler to use".
2. Pick an mpv shader (`.glsl`). The file is copied into this extension (`ext-data/player-mpv/shaders/` in your profile), added to "Upscaler to use", and selected. It keeps working if you delete the original, and it stays when you reinstall the extension.
3. To apply several shaders together, pick them at once. They become one choice and are applied in file name order (prefix the names with `1_`, `2_` and so on to set the order).
4. While a shader you added is selected, a "Delete" button appears. It removes the copy from the extension.

Shaders with a very large single pass (such as ArtCNN C4F32) cannot be added. With this playback method, converting them takes several minutes, during which the video can neither play nor be closed (each pass can be up to 64 KB; the C4F16 versions of ArtCNN work).

Follow the license of each shader you add.

## Notes

- Windows only.
- The mpv library (`libmpv-2.dll`, about 50 MB) is included in the extension. Nothing else needs to be installed.
- Subtitle files must be UTF-8.
- Videos on the web and files inside archives are not handled.
- Players inside skins are not affected. This extension works in the viewer.
- mpv's own on-screen controls, key bindings, configuration files, and scripts are turned off. The viewer handles all input.

## How it works

WhiteCanvas passes its viewer window to the extension. The extension loads `libmpv-2.dll` from its own folder at run time and lets mpv draw the video inside that window, behind the (transparent) page. The page's controls stay on top.

The library is loaded at run time and not linked into the extension, so you can replace `bin/windows/libmpv-2.dll` in the installed extension with another build of the same interface.

`libmpv-2.dll` is too large to keep in this repository. It is downloaded when the `.wce` is packed, from the address in `.wcefetch.json`, and checked against the sha256 written there.

## License

The extension's own code is under the MIT License ([LICENSE](LICENSE)). The Rust libraries it uses are listed in `THIRD-PARTY-NOTICES.txt`.

The shaders in `shaders/` (Anime4K and ArtCNN) are also separate works, both under the MIT License. The full license texts are in [`third-party/`](third-party/) and `THIRD-PARTY-NOTICES.txt`.

`libmpv-2.dll` is a separate work and is not covered by that license. It is mpv built with FFmpeg and other libraries, under the **GNU Lesser General Public License version 2.1 or later**. The license texts and the build settings are in [`licenses/mpv/`](licenses/mpv/). The complete corresponding source and the build scripts are published with each release of [WhiteCanvas-mpv](https://github.com/WhiteCanvas-dev/WhiteCanvas-mpv/releases).
