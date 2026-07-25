#!/bin/sh
set -eu

: "${TZ:=Asia/Kolkata}"
: "${DAILY_MERGE_LOOKBACK_DAYS:=3}"
: "${DAILY_MERGE_CRF:=20}"
: "${RECORDINGS_DIR:=/recordings}"

recordings_dir=$RECORDINGS_DIR

case "$DAILY_MERGE_LOOKBACK_DAYS" in
  ''|*[!0-9]*)
    echo "DAILY_MERGE_LOOKBACK_DAYS must be a positive integer." >&2
    exit 1
    ;;
esac

if [ "$DAILY_MERGE_LOOKBACK_DAYS" -lt 1 ]; then
  echo "DAILY_MERGE_LOOKBACK_DAYS must be at least 1." >&2
  exit 1
fi

if [ ! -d "$recordings_dir" ]; then
  echo "Recording directory does not exist: $recordings_dir" >&2
  exit 1
fi

make_concat_list() {
  input_dir=$1
  day=$2
  list_file=$3
  manifest_file=$4

  : > "$list_file"
  : > "$manifest_file"

  # Recorder files are named <model>_YYYYMMDD_HHMMSS.<format>. Sorting their
  # paths gives chronological order inside a single model's directory.
  find "$input_dir" -maxdepth 1 -type f \( \
    -name "*_${day}_*.mp4" -o \
    -name "*_${day}_*.mkv" -o \
    -name "*_${day}_*.ts" \
  \) -print0 | sort -z | while IFS= read -r -d '' video; do
    # Stripchat usernames only use URL-safe characters, so every recorder
    # output path can be safely represented as a single-quoted ffconcat path.
    printf "file '%s'\n" "$video" >> "$list_file"
    stat -c '%n|%s|%Y' "$video" >> "$manifest_file"
  done
}

merge_one_day() {
  model_dir=$1
  model=$2
  day=$3
  daily_dir="$model_dir/daily"
  output="$daily_dir/$day.mp4"
  list_file="$daily_dir/.$day.concat.txt"
  manifest="$daily_dir/.$day.inputs"
  next_manifest="$daily_dir/.$day.inputs.next"
  output_tmp="$daily_dir/.$day.tmp.mp4"

  mkdir -p "$daily_dir"
  make_concat_list "$model_dir" "$day" "$list_file" "$next_manifest"

  if [ ! -s "$list_file" ]; then
    rm -f "$list_file" "$next_manifest"
    return
  fi

  if [ -s "$output" ] && [ -f "$manifest" ] && cmp -s "$manifest" "$next_manifest"; then
    rm -f "$list_file" "$next_manifest"
    echo "[$model/$day] already current"
    return
  fi

  rm -f "$output_tmp"
  echo "[$model/$day] combining $(wc -l < "$list_file" | tr -d ' ') recording(s)"

  # Stream copying is fast and preserves quality. If the day's sessions do
  # not have compatible streams, make a universally playable MP4 instead.
  if ! ffmpeg -hide_banner -loglevel warning -y -f concat -safe 0 -i "$list_file" \
    -map 0:v:0? -map 0:a? -c copy -movflags +faststart "$output_tmp"; then
    rm -f "$output_tmp"
    echo "[$model/$day] stream-copy failed; re-encoding the daily video"
    ffmpeg -hide_banner -loglevel warning -y -f concat -safe 0 -i "$list_file" \
      -map 0:v:0? -map 0:a? -c:v libx264 -preset veryfast -crf "$DAILY_MERGE_CRF" \
      -c:a aac -b:a 192k -movflags +faststart "$output_tmp"
  fi

  mv -f "$output_tmp" "$output"
  mv -f "$next_manifest" "$manifest"
  rm -f "$list_file"
  echo "[$model/$day] wrote $output"
}

offset=1
while [ "$offset" -le "$DAILY_MERGE_LOOKBACK_DAYS" ]; do
  day=$(date -d "$offset day ago" +%Y%m%d)
  for model_dir in "$recordings_dir"/*; do
    [ -d "$model_dir" ] || continue
    model=$(basename "$model_dir")
    [ "$model" = "daily" ] && continue
    merge_one_day "$model_dir" "$model" "$day"
  done
  offset=$((offset + 1))
done
