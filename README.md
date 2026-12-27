<img src="assets/icon-readme.png" width="96" alt="Leveling Reality icon">

# Leveling Reality

Standalone app for Windows and Mac that evens out loudness across
an album. Drop the tracks in, pick a target, export leveled
copies. It lives outside the DAW and works on finished files.
There's no playback in it on purpose.

**[Download the latest release](https://github.com/shawnrodis/LevelingReality/releases/latest)**

![Leveling Reality main window](docs/screenshots/leveling-reality-main-v3.png)

![Tracks measured and leveled, with soft clip on](docs/screenshots/leveling-reality-tracks-v1.png)

![Exporting, with progress and CPU usage](docs/screenshots/leveling-reality-exporting-v1.png)

## How it works

- Drop tracks into the window (or use Add tracks). Supported
  input: WAV, AIFF, FLAC, MP3/MP2, M4A/AAC (including ALAC),
  OGG/Vorbis, CAF, and audio in MKV/MKA. Mixed formats in one
  batch are fine. Opus and WMA are not supported yet.
- Each track gets measured: integrated LUFS (BS.1770, same
  measurement as Mastering Reality), true peak, length, and mono
  correlation.
- Target knob snaps to platform values: -19 Spotify Quiet,
  -16 Apple Music, -15 Deezer, -14 Spotify / YouTube / Amazon /
  Tidal (default), -11 Spotify Loud, -9 CD/club. Turning it
  briefly shows the platform name.
- Ceiling knob, -1.0 dBTP by default. If hitting the target would
  push a track's true peak past the ceiling, that track's gain is
  held back and flagged ceiling-limited instead of clipping.
- Three modes: every track to the target, album average to the
  target (shifts the whole album by one offset and keeps the
  relative balance between tracks), or analyze only, which just
  reports each track's LUFS and true peak.
- Optional soft clip: when a track is ceiling-limited, extra
  gain is soft-clipped so it still reaches the target LUFS
  without passing the ceiling. Off by default.
- Export writes leveled copies to your Downloads folder by
  default (or a folder you pick; it remembers). Originals are
  never touched, and an existing file is never overwritten.
  Exports are WAV at the source sample rate and bit depth.
  FLAC comes out as lossless WAV, and lossy inputs (MP3, AAC,
  Vorbis) as WAV too, so nothing gets re-encoded lossy. The
  report notes the output format.
- Measuring and exporting show a progress bar with ETA and a
  CPU gauge, and there's an Open export folder button when
  they're done.
- A `leveling-report.txt` lands with the exports: per-track LUFS
  and true peak before/after, gain applied (and soft clip drive
  when used), and the album spread before and after.

## Install

Windows: run the Setup exe. It's unsigned, so SmartScreen may
warn the first time: More info, then Run anyway.

Mac: open the DMG and drag Leveling Reality into Applications.
Unsigned, so the first launch needs right-click, Open (or
`xattr -dr com.apple.quarantine "/Applications/Leveling Reality.app"`).

The app checks for updates when it opens and installs them itself.
If tracks are loaded or an export is running, it waits and shows
an Update now button instead of interrupting. Settings also has
Check for updates, Reinstall / patch, screenshot capture (saves
to Downloads), and a diagnostics log toggle with Copy log and Send log. Send log opens a prefilled GitHub issue in your browser with the recent log (paths/usernames redacted, truncated to fit) — review and edit it there; nothing is sent until you submit. The
log (on by default) records startup/build, import/decode health,
measure/export progress and results, and update events. If the
app crashes, a timestamped `LevelingReality-crash-….log` report
(version/build, panic, backtrace, recent log) is written to
your Downloads folder — send that file when reporting it.

## Donations

Free and open source, and staying that way. Donations are optional,
any amount, none expected.

- **Venmo:** [@Shawn-Rodis](https://venmo.com/u/Shawn-Rodis)
- **Cash App:** [$ShawnRodis](https://cash.app/$ShawnRodis)

## License

GPL-3.0. See [LICENSE](LICENSE).
