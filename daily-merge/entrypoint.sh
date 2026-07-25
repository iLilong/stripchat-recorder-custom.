#!/bin/sh
set -eu

: "${TZ:=Asia/Kolkata}"
: "${DAILY_MERGE_TIME:=00:30}"

# Lets an administrator run one merge immediately with:
# docker compose run --rm daily-merge /usr/local/bin/daily-merge.sh
if [ "$#" -gt 0 ]; then
  exec "$@"
fi

case "$DAILY_MERGE_TIME" in
  [01][0-9]:[0-5][0-9]|2[0-3]:[0-5][0-9]) ;;
  *)
    echo "DAILY_MERGE_TIME must use 24-hour HH:MM format; received: $DAILY_MERGE_TIME" >&2
    exit 1
    ;;
esac

hour=${DAILY_MERGE_TIME%:*}
minute=${DAILY_MERGE_TIME#*:}

mkdir -p /var/log/daily-merge
printf '%s %s * * * /usr/local/bin/daily-merge.sh >> /var/log/daily-merge/daily-merge.log 2>&1\n' \
  "$minute" "$hour" > /etc/crontabs/root

echo "Daily merge scheduled for $DAILY_MERGE_TIME ($TZ)."
exec crond -f -l 2 -L /dev/stdout
