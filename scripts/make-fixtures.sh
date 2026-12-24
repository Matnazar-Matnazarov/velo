#!/bin/sh
# Generates the 5 s, 720p test clips used by the test suites (1 s GOP, B-frames).
# ffmpeg is only a test-time dependency; velo itself never uses it.
set -eu
d=${1:-/var/tmp/velo-fixtures}
mkdir -p "$d"
src="-hide_banner -loglevel error -y -f lavfi -i testsrc2=size=1280x720:rate=30:duration=5 -f lavfi -i sine=frequency=440:duration=5"
ffmpeg $src -c:v libx264 -profile:v high -pix_fmt yuv420p -g 30 -bf 2 -c:a aac "$d/h264_high.mp4"
ffmpeg $src -c:v libx264 -profile:v high -pix_fmt yuv420p -g 30 -bf 2 -c:a libopus "$d/h264_high.mkv"
ffmpeg $src -c:v libx264 -profile:v baseline -pix_fmt yuv420p -g 30 -c:a aac "$d/h264_base.mp4"
ffmpeg $src -c:v libx265 -pix_fmt yuv420p -x265-params log-level=error:keyint=30:min-keyint=30 -c:a aac "$d/hevc.mp4"
ffmpeg $src -c:v libx265 -pix_fmt yuv420p10le -x265-params log-level=error:keyint=30:min-keyint=30 -c:a aac "$d/hevc10.mkv"
ffmpeg $src -c:v libvpx-vp9 -b:v 1M -g 30 -c:a libopus "$d/vp9.webm"
ffmpeg $src -c:v libsvtav1 -g 30 -c:a libopus "$d/av1.mkv"

# Two audio tracks, two text subtitle tracks and chapters; then the same in
# MP4, a clip turned 90 degrees clockwise and one with non-square pixels.
t=$(mktemp -d)
trap 'rm -rf "$t"' EXIT
printf '1\n00:00:00,500 --> 00:00:02,000\nSalom dunyo\n\n2\n00:00:03,000 --> 00:00:04,500\nIkkinchi\nqator\n' > "$t/uz.srt"
printf '1\n00:00:00,500 --> 00:00:02,000\nHello, world\n' > "$t/en.srt"
printf ';FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=2000\ntitle=Kirish\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=2000\nEND=5000\ntitle=Asosiy qism\n' > "$t/chapters"
q="-hide_banner -loglevel error -y"
ffmpeg $q -i "$d/h264_high.mp4" -f lavfi -i sine=frequency=880:duration=5 -i "$t/uz.srt" -i "$t/en.srt" -i "$t/chapters" \
  -map 0:v -map 0:a -map 1:a -map 2 -map 3 -map_metadata 4 -map_chapters 4 -c:v copy -c:a aac -c:s:0 srt -c:s:1 ass \
  -metadata:s:a:0 language=uzb -metadata:s:a:1 language=eng -metadata:s:a:1 title=Commentary \
  -metadata:s:s:0 language=uzb -metadata:s:s:1 language=eng "$d/tracks.mkv"
ffmpeg $q -i "$d/tracks.mkv" -map 0:v -map 0:a -map 0:s:0 -c:v copy -c:a copy -c:s mov_text -map_chapters -1 "$d/tracks.mp4"
ffmpeg $q -display_rotation:v:0 -90 -i "$d/h264_high.mp4" -c copy "$d/rotated.mp4"
ffmpeg $q -i "$d/h264_high.mp4" -vf scale=720:576,setsar=64/45 -c:v libx264 -c:a copy "$d/anamorphic.mp4"

# Sound that MP4 files also call "mp4a", as AAC.
ffmpeg $q -i "$d/h264_high.mp4" -c:v copy -c:a libmp3lame "$d/mp3.mp4"

# Transport streams, the second with the 192-byte packets of cameras and discs.
ffmpeg $q -i "$d/h264_high.mp4" -c copy "$d/h264.ts"
ffmpeg $q -i "$d/hevc.mp4" -c copy -mpegts_m2ts_mode 1 "$d/hevc.m2ts"
# Its clock, which has 33 bits, starts over in the middle.
ffmpeg $q -i "$d/h264_high.mp4" -c:v copy -c:a mp2 -b:a 192k -ac 2 -output_ts_offset 95440 "$d/wrap.ts"
