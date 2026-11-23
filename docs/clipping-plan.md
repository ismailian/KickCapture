# Clipping pipeline: design plan

Status: all five steps of the build order are implemented (v0.8.0).

## Decisions

- **Chat is used** as a detection signal, recorded during `record` / `watch`.
- **FFmpeg may be used for rendering** (captions, 9:16). Recording and cutting stay pure Rust.
- **Transcription uses the OpenAI API**, with the model as a parameter (`whisper-1` or the GPT
  transcription models). Clip-based first: only clips (plus context) are sent.
- **Publishing is manual.** Every clip is reviewed by hand; `kickcapture publish <clip or recording>`
  is the only way anything reaches YouTube. Automatic uploads (`--upload`, `auto_upload`) were removed.

## Goal

Turn a recorded stream into short highlight clips automatically:

1. Record the stream (entirely, or for a set duration).
2. Extract the audio.
3. Transcribe it.
4. Find the highlight moments (reactions, climaxes).
5. Put every signal on one timeline.
6. Cut each moment into a clip and save it under `clips/`.

Later: burned-in captions with a yellow highlight, and a 9:16 version for YouTube Shorts and other social platforms.

## Summary of changes to the original idea

- **Use chat activity as a signal.** It is probably the strongest and cheapest one.
- **Combine signals instead of choosing between audio and transcript.** Each one misses moments the others catch.
- **Make clip windows smarter than a fixed 30 seconds.** Include the setup before the moment and cut on sentence boundaries.
- **Add a human review step** before anything is uploaded.
- **Use FFmpeg only for the final rendering stage** (captions, 9:16). Recording and cutting stay pure Rust.

## Step by step

### 1. Recording

Keep it as is. Two things already in the recorder help the clipping stages:

- Each segment's wall-clock time (`EXT-X-PROGRAM-DATE-TIME`) is stored in `manifest.json`. Chat messages and other real-time events can therefore be mapped onto the video timeline exactly.
- Kick's segments are about 2 seconds long and each starts on a keyframe. Cutting on segment boundaries needs no re-encoding, so step 6 can stay pure Rust.

Later option: run the analysis while the stream is still recording, so clips are ready minutes after it ends. This does not need to come first.

### 2. Audio extraction

No FFmpeg needed:

- The TS file carries AAC audio on its own track. KickCapture already parses TS, so pulling those audio frames out is straightforward.
- `symphonia` (a pure-Rust decoder) decodes them to raw samples.
- Convert the samples to 16 kHz mono, the format Whisper expects.

### 3. Transcription

Whisper is a good choice. Practical notes:

- **Speed depends on hardware.** On a CPU, the small model takes very roughly as long as the stream itself (a 4-hour stream takes hours). A GPU is many times faster.
- **Cloud APIs** (Deepgram, AssemblyAI) cost money per hour of audio but need no local hardware.
- **Whisper invents text during silence and music**, which is common in streams. Run a voice-activity filter first and only transcribe the parts with speech.
- **Ask for word-level timestamps now.** The yellow-highlight captions need them later.

### 4. Finding the moments

Score several signals together, because each one misses things:

| Signal | Good at | Misses |
|---|---|---|
| **Chat activity** (message-rate spikes, emote spam like KEKW, "W") | Almost everything viewers found exciting. Cheap and strong; most auto-clippers rely on it | Moments the chat did not react to |
| **Audio loudness spikes** | Screams, rage, hype | Funny lines said calmly |
| **Sound-type detection** (a small model that tags laughter, screaming, applause) | Laughter is a great clip marker | Needs a model |
| **Transcript scored by an AI language model** | Stories, jokes and drama that sound calm | Costs money or GPU time per hour of stream |
| **Kick's own viewer clips** | Moments people already chose | Depends on what Kick exposes |

Details that matter:

- **Loudness should be relative.** Measure "loud for this streamer right now" against a rolling baseline, not a fixed volume. Streamers' normal levels differ a lot.
- **Chat lags the moment.** Viewers react about 3 to 10 seconds after something happens, so a chat spike points slightly back in time.
- **Record chat alongside the video,** timestamped against the stream, so it can be aligned through the manifest's wall-clock times.

### 5. Timeline

This step mostly disappears. Whisper already outputs every phrase with start and end times, essentially subtitles.

All signals (chat, loudness, transcript) are mapped onto one timeline: media time in `recording.ts`. If the recording has gaps (missing segments), map times through the manifest so clip cuts land in the right place.

### 6. Cutting clips

A fixed ±15-second window often cuts off the setup or ends mid-sentence. Instead:

- **Include the setup:** start about 20 seconds before the peak and end 5 to 10 seconds after it.
- **Snap to sentence boundaries** from the transcript, so no word gets cut.
- **Allow 15 to 60 seconds** (Shorts can be up to 60).
- **Merge overlapping candidates,** rank them, and keep the top few per hour.

Output per clip:

```text
clips/
  01/
    clip.ts      lossless cut on segment boundaries
    clip.srt     subtitles for the clip
    clip.json    score, the signals behind it, transcript
  02/
  ...
```

### Review step

Add a review step before anything is uploaded, for example a simple page listing the clips with Keep / Discard. Automatic detection will produce bad picks, and the roadmap already says "upload *approved* clips".

## Future: captions and 9:16

This is where "no FFmpeg" stops being realistic. Burning in captions and reframing means decoding and re-encoding video; rewriting that in pure Rust would be a huge, slow project. Keep recording and clipping FFmpeg-free, and use FFmpeg only for this rendering step.

- **Captions:** use the word-level timestamps to build a styled subtitle file (ASS) with the yellow word highlight, and have FFmpeg burn it in.
- **9:16 layout:** streams are usually gameplay plus a facecam. The common Shorts layout is facecam on top, gameplay below.
  - Reliable approach: a crop layout set once per channel.
  - Later upgrade: detect the face automatically.
  - Fallback that always works: fit the 16:9 video into 9:16 over a blurred background.
- **Upload as Shorts** using the existing YouTube publishing support.

## Rights

If these are other people's streams, uploading clips will probably bring Content ID claims or copyright strikes on the YouTube channel. It is fine for your own streams or for channels that allow clipping. This affects how much automatic uploading makes sense.

## Build order

1. **Done (v0.6.0):** audio extraction, loudness detection and lossless segment-boundary cutting into `clips/` (`kickcapture clips <dir>`).
2. **Done (v0.6.0):** chat recording during the recording (`chat.ndjson`), used as a detection signal.
3. **Done (v0.7.1 clips, v0.8.0 whole streams):** OpenAI transcription (`kickcapture transcribe`, `--full` for the whole stream in resumable chunks), sentence-boundary snapping and `clip.srt`. Timestamps need `whisper-1`; the GPT models return text only.
4. **Done (v0.8.0):** a language model finds the moments (`clips --ai`): the transcript in 15-minute sections with chat and loudness markers, 14 kinds of moments, strict JSON answers with scores, titles, hooks and reasons, combined with the signals. The review page (`kickcapture review`) keeps or discards clips and edits titles.
5. **Done (v0.8.0):** rendering with FFmpeg (`kickcapture render`): captions with the spoken word highlighted, 9:16 layouts (blurred background, crop, facecam over gameplay per channel); `publish --approved` uploads the kept clips as Shorts.

## Architecture

- New crate: `kickcapture-clips`, consuming recordings from the core engine.
- Each stage saves its output as a file and resumes after interruptions, the same way the recorder does. Candidate files:
  - `audio.pcm` (or `.wav`)
  - `chat.ndjson`
  - `transcript.json` (phrases and words with timestamps)
  - `signals.json`
  - `candidates.json`
  - `clips/`

## Implementation notes (v0.6.0)

- Kick moved chat from Pusher to Centrifugo. The anonymous path is: channel API (channel and chatroom
  ids) -> `POST web.kick.com/api/v1/realtime/channels/<id>/chat/connection` (server URL) ->
  `POST .../realtime/auth/connection` (guest token) -> websocket `connect` + `subscribe` to
  `chatrooms.<chatroom>.v2`.
- Segment length differs per channel (2 s on some, about 4.2 s on others), so cut precision is 2-4 s.
- Signals are capped softly (tanh), not clamped: with a hard clamp, strong moments form plateaus and
  noise picks the peak inside them.

## Open questions

- Are the clips for your own streams or other people's? (Affects how much publishing makes sense.)
- `whisper-1` is the only OpenAI model with timestamps and is deprecated (2027-02-26). Before then,
  captions need another timestamp source (aligning GPT text to the audio, or another provider).
  With a text-only model, moment finding still works (30-second chunks), but captions need timestamps.
- Face detection for the 9:16 split layout (today the facecam region is set once per channel).
