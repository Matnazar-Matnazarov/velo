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
