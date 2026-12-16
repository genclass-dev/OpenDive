# How the pictures are made

The drawn pictures, the film and two of the GIFs in `docs/media` are built from this folder.
The rest are recordings and cannot be built again from here; they are listed at the end.

## Tools

- Node 22.
- Playwright with its own Chromium. The files here were made with a pre-release of Playwright
  1.66 (Chromium 159, build 1255). There is no `package.json` in this folder: install
  Playwright where Node can find it (`npm i playwright`, then
  `npx playwright install chromium`), or set `PLAYWRIGHT_PATH` to the folder of an existing
  install. `CHROME_PATH` picks another browser program.
- ffmpeg 8.0 for the film and the GIFs.

Everything runs headless. Run the commands from this folder.

## One line per file

| File | Size in pixels | Command |
|---|---|---|
| `runs.js` | | `node build-data.mjs` |
| `../banner.png` | 1800 x 720 | `node render.mjs banner.html ../banner.png 900 360` |
| `../how-it-works.png` | 1800 x 940 | `node render.mjs how.html ../how-it-works.png 900 470` |
| `../speed.png` | 1800 x 860 | `node render.mjs speed.html ../speed.png 900 430` |
| `../film-poster.png` | 1280 x 720 | `node still.mjs 26600 ../film-poster.png` |
| `../opendive.mp4` | 1920 x 1080 | the two film commands below |
| `../demo-form.gif` | 800 x 450 | the first GIF command below |
| `../demo-export.gif` | 800 x 450 | the second GIF command below |

`build-data.mjs` reads the recorded runs in `runs/` and the benchmark results in
`docs/bench/*.json` and writes `runs.js`, which the film and `speed.html` load. Run it first
when either of those changes. `render.mjs` saves at twice the width and height it is given.
`still.mjs` takes the time of the frame in milliseconds.

## The film

The film is `video.html` and `video.js`: 58 seconds, drawn one frame at a time.

```bash
node film.mjs frames 30 1.5
```

```bash
ffmpeg -framerate 30 -i frames/%05d.jpg -c:v libx264 -preset slow -crf 19 -pix_fmt yuv420p -movflags +faststart ../opendive.mp4
```

The first command writes 1,740 pictures into `frames/`, numbered from `00000.jpg`. Delete the
folder when you are done; do not add it to the repository.

## The two GIFs

Both are cut from the film's frames, so render those first. Each starts after its scene has
faded in, so the first frame is fully drawn, and stops before the scene fades out.

```bash
F="fps=15,scale=800:-1:flags=lanczos,split[a][b];[a]palettegen=stats_mode=full[p];[b][p]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle"
```

```bash
ffmpeg -framerate 30 -start_number 128 -t 15.9334 -i frames/%05d.jpg -vf "$F" -loop 0 ../demo-form.gif
```

```bash
ffmpeg -framerate 30 -start_number 641 -t 15.8334 -i frames/%05d.jpg -vf "$F" -loop 0 ../demo-export.gif
```

Frame 128 is 4.27 s into the film and frame 641 is 21.37 s. If the times in `video.js` change
(the table `T` near the top), change these two numbers with them.

## Before you keep a picture

Open it and look. For the film and the GIFs look at the first frame, the last frame and a few
in between: no text cut off at the edge of the side panel, and the numbers the same as in the
README.

## What cannot be built from here

- `runs/*.jsonl` are recorded runs of the practice desktop with a live model, one event per
  line with its time in milliseconds. The program that recorded them is not in this
  repository.
- `../live-calculator.gif` and `../live-textedit.gif` are screen recordings of a real Mac.
- `../app/*.png` are captures of the desktop app's own windows. They were taken with the
  app's developer switch (`OPENDIVE_FAKE=1`, with `OPENDIVE_FAKE_SCRIPT` and `OPENDIVE_SHOTS`;
  the header of `crates/app/src/fake.rs` lists the steps). That opens the real app windows on
  a Mac, so it cannot run headless.
