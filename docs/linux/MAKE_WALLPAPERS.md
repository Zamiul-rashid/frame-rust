# frame-rust on Linux: making your own wallpapers

The easiest wallpaper is a single video or picture. A web page is the next step, and a scene is
the hardest. To add and choose wallpapers, see the [user guide](USER_GUIDE.md). The command
checks and notes on behaviour below were written for Linux.

## Supported files

| Kind | Files |
|---|---|
| Video | `.mp4` `.mkv` `.webm` `.mov` `.avi` `.m4v` `.wmv` |
| Animated picture | `.gif`, animated `.webp` |
| Still picture | `.png` `.jpg` `.jpeg` `.webp` `.bmp` |
| Web page | `.html` `.htm` |
| Scene | A Wallpaper Engine scene folder or `.pkg` file |
| Live2D model | `*.model3.json`, with the files it refers to |
| Archive | `.zip` `.7z`, unpacked on import (at most 1 GiB and 5000 files). `.rar` does not work. |

Programs (`.exe` wallpapers) do not work on Linux.

Animated WebP is played by the web engine. It uses more memory, and the speed and frame rate
settings do not apply to it.

A video or picture needs nothing else: add the file with **Import**.

## Folder layout

A wallpaper with its own title, preview and settings is one folder:

```text
my-web/
  project.json     describes the wallpaper
  index.html       the file named in "file"
  preview.jpg      thumbnail shown in the library (optional)
```

## project.json

| Field | Meaning |
|---|---|
| `title` | Name shown in the library |
| `type` | `video`, `web`, `scene` or `live2d` |
| `file` | Main file, as a path inside the folder. `..` is not allowed. |
| `preview` | Thumbnail file. Without it, `preview.jpg`, `.png`, `.gif` or `.jpeg` is used. |
| `tags` | List of words |
| `general.properties` | Settings the user can change in the right panel |

Each entry in `general.properties` has a name and these fields:

| Field | Meaning |
|---|---|
| `type` | `bool`, `slider`, `color`, `combo`, `textinput`, or `text` (a heading) |
| `text` | Label shown to the user |
| `value` | Starting value. A color is `"r g b"`, each from 0 to 1. |
| `min`, `max` | Range of a slider |
| `options` | Choices of a combo: a list of `{ "label": ..., "value": ... }` |
| `order` | Position in the list |

## A web wallpaper example

Make a folder called `my-web` with these two files.

`project.json`:

```json
{
  "title": "Slow Circle",
  "type": "web",
  "file": "index.html",
  "general": {
    "properties": {
      "circlecolor": { "order": 0, "text": "Circle color", "type": "color", "value": "0.3 0.6 1.0" },
      "speed": { "order": 1, "text": "Speed", "type": "slider", "value": 1, "min": 0, "max": 3 }
    }
  }
}
```

`index.html`:

```html
<!DOCTYPE html>
<html>
<head>
<meta charset="utf-8">
<style>
  html, body { margin: 0; height: 100%; overflow: hidden; background: #101418; }
  canvas { display: block; width: 100%; height: 100%; }
</style>
</head>
<body>
<canvas></canvas>
<script>
  const canvas = document.querySelector("canvas");
  const ctx = canvas.getContext("2d");
  let color = "rgb(77, 153, 255)";
  let speed = 1;
  let angle = 0;
  let last = 0;

  // frame-rust calls this with the values from project.json, and again when you change them.
  window.wallpaperPropertyListener = {
    applyUserProperties(props) {
      if (props.circlecolor) {
        const rgb = props.circlecolor.value.split(" ").map(v => Math.round(v * 255));
        color = "rgb(" + rgb.join(",") + ")";
      }
      if (props.speed) speed = Number(props.speed.value);
    }
  };

  function resize() {
    canvas.width = window.innerWidth;
    canvas.height = window.innerHeight;
  }
  window.addEventListener("resize", resize);
  resize();

  // requestAnimationFrame follows the frame rate limit and stops while the wallpaper is paused.
  function draw(now) {
    angle += Math.min(now - last, 100) / 1000 * speed;
    last = now;
    const w = canvas.width, h = canvas.height;
    const orbit = Math.min(w, h) * 0.25;
    ctx.clearRect(0, 0, w, h);
    ctx.fillStyle = color;
    ctx.beginPath();
    ctx.arc(w / 2 + Math.cos(angle) * orbit, h / 2 + Math.sin(angle) * orbit, orbit * 0.3, 0, Math.PI * 2);
    ctx.fill();
    requestAnimationFrame(draw);
  }
  requestAnimationFrame(draw);
</script>
</body>
</html>
```

To add it, use **Import**, then **Import Folder…**, and choose `my-web`.

### What a web page can use

- `window.wallpaperPropertyListener` with `applyUserProperties`, `applyGeneralProperties`
  (gives `fps` and `language`) and `setPaused`.
- `wallpaperRegisterAudioListener` for sound visualisers, and the
  `wallpaperRegisterMedia...Listener` functions for what a media player is playing. There is no
  album art on Linux.
- Mouse movement reaches the page on GNOME. Clicks and dragging never do.
- Each wallpaper folder has its own `localStorage`.
- Links that redirect to websites are blocked unless you turn on **Settings**, **Playback &
  Rules**, **Allow web wallpapers to open websites**.

Web wallpapers run in a sandbox. See [Troubleshooting](TROUBLESHOOTING.md) if they do not start.

## A scene example

Scenes use Wallpaper Engine's format. Without the Wallpaper Engine editor you can only write
very simple ones by hand. A plain colored panel:

`project.json`:

```json
{ "title": "Plain Panel", "type": "scene", "file": "scene.json" }
```

`scene.json`:

```json
{
  "general": {
    "orthogonalprojection": { "width": 1920, "height": 1080 },
    "clearcolor": "0.05 0.08 0.2"
  },
  "objects": [
    { "name": "panel", "solid": true, "color": "0.9 0.4 0.1", "origin": "960 540 0", "size": "600 300" }
  ]
}
```

Scenes that react to mouse clicks do not work on Linux. Many Workshop scenes need the Wallpaper
Engine assets folder, which comes with your own copy of Wallpaper Engine.

## Test before you use it

These commands are optional. Run them in a Terminal from the folder that contains `my-web`.

Check that the folder is recognized (opens no window):

```sh
frame-tools list-library --extra-dir .
```

Draw one frame of a scene into a picture file (opens no window):

```sh
frame-tools render-scene my-scene --out scene.png --size 960x540
```

Show a web wallpaper on the desktop for 30 seconds:

```sh
frame-tools run-web my-web --seconds 30
```

## Keep it light

- The default limit is 30 frames per second (**Target framerate** in Settings). Draw with
  `requestAnimationFrame` so your page follows it.
- The limit does not slow down videos. They play at their own frame rate, so save them at
  30 frames per second.
- While paused, `requestAnimationFrame`, `setInterval`, videos and CSS animations stop, and
  `document.hidden` is true. `setTimeout` chains keep running, so avoid them for animation.
- A window that only partly covers the wallpaper does not pause it.
- Use a video no larger than your screen.

## Licences

Before you use or share something you downloaded, check what its licence allows.

| Source | What that usually means |
|---|---|
| Wallhaven, MotionBGs, Wallsflow | For your own use. Do not share or republish. |
| NASA | Public domain |
| Wikimedia | CC0 and public domain are free to use. CC-BY needs you to name the author. CC-BY-SA also needs you to share changes under the same licence. |
| Free Catalog | MIT |
| Steam Workshop | Set by each creator |

Wallpapers downloaded with **Download & Apply** keep the author, licence and source address in the
`description` field of their `project.json`, when the source gave them. Do not put other
people's work, or files from Wallpaper Engine, into something you publish without permission.
