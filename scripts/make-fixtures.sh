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
# VP9 that shows pictures long after it has decoded them.
for pass in 1 2; do
  ffmpeg $src -an -vf noise=alls=6:allf=t -c:v libvpx-vp9 -b:v 600k -g 120 -auto-alt-ref 6 -lag-in-frames 25 \
    -cpu-used 4 -pass $pass -passlogfile "$d/vp9_again" "$d/vp9_again.webm"
done
rm -f "$d"/vp9_again*.log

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
ffmpeg $q -i "$d/tracks.mkv" -map 0:v -map 0:a:0 -c copy "$d/chapters.mp4"
# Subtitles that are pictures: a white block at the times of the text above, as
# on a Blu-ray, on a DVD and on television.
bytes() { for b; do printf "\\$(printf %03o "$b")"; done; }
segment() { # KIND, time in ms, then what is in it
  kind=$1 at=$(($2 * 90)); shift 2
  printf PG
  bytes $((at >> 24)) $((at >> 16 & 255)) $((at >> 8 & 255)) $((at & 255)) 0 0 0 0 "$kind" $(($# >> 8)) $(($# & 255)) "$@"
}
clear() { # when
  segment 22 "$1" 5 0 2 208 16 0 1 0 0 0 0
  segment 23 "$1" 1 0 1 64 2 88 2 128 0 60
  segment 128 "$1"
}
# Each a run of 640 pixels in the first colour.
rows=$(for _ in $(seq 60); do echo 0 194 128 1 0 0; done)
block() { # from, to
  segment 22 "$1" 5 0 2 208 16 0 0 128 0 0 1 0 0 0 0 1 64 2 88
  segment 23 "$1" 1 0 1 64 2 88 2 128 0 60
  segment 20 "$1" 0 0 1 235 128 128 255
  segment 21 "$1" 0 0 0 192 0 1 108 2 128 0 60 $rows
  segment 128 "$1"
  clear "$2"
}
# ffmpeg takes the first for the start of the file.
{ clear 0; block 500 2000; block 3000 4500; clear 5000; } > "$t/blocks.sup"
with="$q -i $d/h264_high.mp4 -fix_sub_duration -i $t/blocks.sup -map 0:v -map 1:s"
ffmpeg $with -c copy "$d/pgs.mkv"
ffmpeg $with -c copy -f mpegts -mpegts_m2ts_mode 1 "$d/pgs.m2ts"
ffmpeg $with -c:v copy -c:s dvdsub "$d/vobsub.mkv"
ffmpeg $with -c:v mpeg2video -b:v 4M -c:s dvdsub -f vob "$d/vobsub.vob"
ffmpeg $with -c:v copy -c:s dvbsub "$d/dvbsub.ts"

# Pictures after a keyframe that name ones before it, as in many films.
ffmpeg $q -f lavfi -i testsrc2=s=640x360:r=30:d=10 -pix_fmt yuv420p -c:v libx264 -preset slow \
  -x264-params open-gop=1:bframes=3:b-pyramid=normal:keyint=30:min-keyint=30:ref=4 "$d/open_gop.mp4"
ffmpeg $q -f lavfi -i testsrc2=s=640x360:r=30:d=10 -pix_fmt yuv420p -c:v libx265 -preset medium -tag:v hvc1 \
  -x265-params log-level=error:open-gop=1:bframes=4:keyint=30:min-keyint=30:ref=4 "$d/open_gop_hevc.mp4"
ffmpeg $q -display_rotation:v:0 -90 -i "$d/h264_high.mp4" -c copy "$d/rotated.mp4"
ffmpeg $q -i "$d/h264_high.mp4" -vf scale=720:576,setsar=64/45 -c:v libx264 -c:a copy "$d/anamorphic.mp4"

# Sound that MP4 files also call "mp4a", as AAC.
ffmpeg $q -i "$d/h264_high.mp4" -c:v copy -c:a libmp3lame "$d/mp3.mp4"

# Cut between keyframes; an edit list says what is not to be shown.
ffmpeg $q -ss 1.5 -i "$d/h264_high.mp4" -c copy "$d/cut.mp4"

# Surround sound with a tone of its own in every channel, in all the ways it is
# written: 300 Hz left, 600 right, 900 centre, 60 low effects, 1500 and 1800
# behind.
five="aevalsrc=0.3*sin(2*PI*300*t)|0.3*sin(2*PI*600*t)|0.3*sin(2*PI*900*t)|0.3*sin(2*PI*60*t)|0.3*sin(2*PI*1500*t)|0.3*sin(2*PI*1800*t):s=48000:d=5:c=5.1"
ffmpeg $q -f lavfi -i "$five" -c:a pcm_f32le "$t/five.wav"
for as in "aac surround_aac.mp4" "ac3 surround_ac3.mkv" "ac3 surround_ac3.mp4" "ac3 surround_ac3.ts" "eac3 surround_eac3.mkv" \
  "eac3 surround_eac3.mp4" "eac3 surround_eac3.ts" "dca surround_dts.mkv" "dca surround_dts.ts" "libopus surround_opus.mkv" \
  "libopus surround_opus.mp4" "libvorbis surround_vorbis.mkv" "flac surround_flac.mkv" "flac surround_flac.mp4" \
  "pcm_s24le surround_pcm.mkv" "pcm_s16be surround_pcm.mov" "truehd surround_truehd.mkv" "truehd surround_truehd.mp4"; do
  ffmpeg $q -i "$t/five.wav" -af aformat=channel_layouts=5.1 -strict -2 -c:a ${as% *} "$d/${as#* }"
done
# As on discs.
ffmpeg $q -i "$d/surround_truehd.mkv" -c copy -mpegts_m2ts_mode 1 "$d/surround_truehd.m2ts"
# The same under a small picture.
for as in "ac3 film_ac3.mkv" "eac3 film_eac3.mp4" "dca film_dts.ts" "dca film_dts.mkv" "flac film_flac.mp4" "pcm_s16be film_pcm.mov"; do
  ffmpeg $q -i "$d/h264_base.mp4" -i "$t/five.wav" -map 0:v -map 1:a -vf scale=320:180 -c:v libx264 -g 30 \
    -af aformat=channel_layouts=5.1 -strict -2 -c:a ${as% *} "$d/${as#* }"
done

# Transport streams, the second with the 192-byte packets of cameras and discs.
ffmpeg $q -i "$d/h264_high.mp4" -c copy "$d/h264.ts"
ffmpeg $q -i "$d/hevc.mp4" -c copy -mpegts_m2ts_mode 1 "$d/hevc.m2ts"
# Its clock, which has 33 bits, starts over in the middle.
ffmpeg $q -i "$d/h264_high.mp4" -c:v copy -c:a mp2 -b:a 192k -ac 2 -output_ts_offset 95440 "$d/wrap.ts"

# Parameter sets in front of every keyframe, as streams have them, besides
# those in the header. The tests take the latter away.
ffmpeg $q -i "$d/h264.ts" -c copy "$d/inband.mp4"
ffmpeg $q -i "$d/h264.ts" -c copy -bsf:a aac_adtstoasc -movflags frag_keyframe+empty_moov "$d/inband_fragments.mp4"
ffmpeg $q -i "$d/h264.ts" -c copy "$d/inband.mkv"
ffmpeg $q -i "$d/hevc.m2ts" -c copy "$d/inband_hevc.mp4"

# Colours: ordinary ones that are not what the size suggests, the full range,
# and HDR of both kinds, as every codec writes them; then said by the file alone.
bars="-hide_banner -loglevel error -y -f lavfi -i smptebars=size=1280x720:rate=30:duration=1"
small="-hide_banner -loglevel error -y -f lavfi -i smptebars=size=320x180:rate=30:duration=1"
pq="-color_primaries bt2020 -color_trc smpte2084 -colorspace bt2020nc -color_range tv"
hlg="-color_primaries bt2020 -color_trc arib-std-b67 -colorspace bt2020nc -color_range tv"
ffmpeg $bars -vf scale=out_color_matrix=bt601:out_range=tv -pix_fmt yuv420p -c:v libx264 \
  -color_primaries smpte170m -color_trc smpte170m -colorspace smpte170m -color_range tv "$d/color_601.mp4"
ffmpeg $small -vf scale=out_color_matrix=bt709:out_range=pc -pix_fmt yuv420p -c:v libx264 \
  -color_primaries bt709 -color_trc bt709 -colorspace bt709 -color_range pc "$d/color_full.mkv"
ffmpeg $small -pix_fmt yuv420p10le -c:v libx265 $pq \
  -x265-params log-level=error:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:range=limited "$d/color_pq.mkv"
ffmpeg $small -pix_fmt yuv420p10le -c:v libx265 $hlg \
  -x265-params log-level=error:colorprim=bt2020:transfer=arib-std-b67:colormatrix=bt2020nc:range=limited "$d/color_hlg.mp4"
as_pq=setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc:range=tv
ffmpeg $small -vf $as_pq -pix_fmt yuv420p10le -c:v libvpx-vp9 -profile:v 2 $pq "$d/color_pq.webm"
ffmpeg $small -vf $as_pq -pix_fmt yuv420p10le -c:v libsvtav1 $pq "$d/color_pq_av1.mp4"
# AV1 as graphics cards do not take it.
for f in gray gray10le yuv420p12le yuv422p yuv422p10le yuv444p yuv444p12le; do
  ffmpeg $small -pix_fmt $f -c:v libaom-av1 -cpu-used 8 -crf 10 "$d/av1_$f.mkv"
done
ffmpeg $q -i "$d/h264_high.mp4" -an -c copy $pq "$d/color_said.mp4"
ffmpeg $q -i "$d/h264_high.mp4" -an -c copy $pq "$d/color_said.mkv"

# MPEG-2 in all it is found in, interlaced and not, with what ffmpeg makes of
# the pictures next to it, and MPEG-1. The first two use every coding tool that
# ffmpeg can write.
moving="-f lavfi -i testsrc2=size=352x288:rate=50:duration=4,noise=alls=10:allf=t"
fields="-vf tinterlace=interleave_top,fieldorder=tff -pix_fmt yuv420p -flags +ildct+ilme"
tone="-f lavfi -i sine=frequency=440:duration=4:sample_rate=48000"
pictures() { ffmpeg $q -idct faani -i "$1" -map 0:v -frames:v 40 -fps_mode passthrough -pix_fmt yuv420p -f rawvideo "$2"; }
ffmpeg $q $moving $tone $tone $fields -map 0 -map 1 -map 2 -c:v mpeg2video -b:v 2M -bf 2 -g 12 -aspect 16:9 \
  -c:a:0 ac3 -c:a:1 pcm_dvd -ac 2 -f vob "$d/mpeg2.vob"
ffmpeg $q $moving $tone $fields -c:v mpeg2video -b:v 2M -bf 1 -g 12 -qmax 28 -alternate_scan 1 -intra_vlc 1 \
  -non_linear_quant 1 -dc 10 -c:a mp2 "$d/mpeg2.ts"
ffmpeg $q $moving $tone -vf fps=25 -c:v mpeg2video -b:v 2M -bf 2 -g 12 -pix_fmt yuv420p -c:a ac3 "$d/mpeg2.mkv"
ffmpeg $q $moving $tone -vf fps=25 -c:v mpeg1video -b:v 1M -bf 2 -g 15 -pix_fmt yuv420p -c:a mp2 -f mpeg "$d/mpeg1.mpg"
ffmpeg $q -i "$d/mpeg2.mkv" -an -c copy "$d/mpeg2.mp4"
for f in mpeg2.vob mpeg2.ts mpeg2.mkv mpeg2.mp4 mpeg1.mpg; do pictures "$d/$f" "$d/$f.yuv"; done

# HTTP Live Streaming: films in pieces of 2 s, in the ways they are put up.
hls() { # NAME, then what to make in the folder of that name
  mkdir -p "$d/hls/$1"
  (cd "$d/hls/$1" && shift && ffmpeg $q "$@")
}
film="-f lavfi -i testsrc2=size=640x360:rate=30:duration=10 -f lavfi -i sine=frequency=440:sample_rate=48000:duration=10"
h264="-c:v libx264 -preset veryfast -pix_fmt yuv420p -g 30 -keyint_min 30 -sc_threshold 0 -c:a aac -b:a 96k"
pieces="-f hls -hls_time 2 -hls_playlist_type vod"
hls ts $film $h264 -b:v 600k $pieces -hls_segment_filename '%d.ts' list.m3u8
hls one $film $h264 -b:v 600k $pieces -hls_segment_type fmp4 -hls_flags single_file list.m3u8
# Two qualities, with the sound on its own.
hls mp4 $film -f lavfi -i testsrc2=size=1280x720:rate=30:duration=10 -map 2:v -map 0:v -map 1:a $h264 -b:v:0 2500k -b:v:1 500k \
  $pieces -hls_segment_type fmp4 -master_pl_name master.m3u8 -hls_segment_filename '%v_%d.m4s' \
  -var_stream_map 'v:0,agroup:s,name:high v:1,agroup:s,name:low a:0,agroup:s,default:yes,language:uz,name:sound' '%v.m3u8'
# Two in transport streams, each with its sound.
hls two $film -f lavfi -i testsrc2=size=1280x720:rate=30:duration=10 -map 2:v -map 1:a -map 0:v -map 1:a $h264 -b:v:0 2500k -b:v:1 500k \
  $pieces -master_pl_name master.m3u8 -hls_segment_filename '%v_%d.ts' -var_stream_map 'v:0,a:0,name:high v:1,a:1,name:low' '%v.m3u8'
# Locked, and with sound that has no container.
printf 'velo test key 16' > "$t/key"
printf 'key\n%s\n' "$t/key" > "$t/keyinfo"
hls locked $film $h264 -b:v 600k $pieces -hls_key_info_file "$t/keyinfo" -hls_segment_filename '%d.ts' list.m3u8
cp "$t/key" "$d/hls/locked/key"
hls packed $film -map 0:v $h264 -b:v 600k $pieces -hls_segment_filename 'v%d.ts' video.m3u8 \
  -map 1:a -c:a aac -b:a 96k -f segment -segment_format adts -segment_time 2 \
  -segment_list_type m3u8 -segment_list sound.m3u8 'a%d.aac'
printf '%s\n' '#EXTM3U' '#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="s",NAME="Sound",DEFAULT=YES,URI="sound.m3u8"' \
  '#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360,AUDIO="s"' video.m3u8 > "$d/hls/packed/master.m3u8"
