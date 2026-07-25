FROM alpine:3.22

RUN apk add --no-cache coreutils ffmpeg tzdata

COPY daily-merge.sh entrypoint.sh /usr/local/bin/
RUN chmod +x /usr/local/bin/daily-merge.sh /usr/local/bin/entrypoint.sh

ENTRYPOINT ["/usr/local/bin/entrypoint.sh"]
