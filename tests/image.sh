#!/usr/bin/env bash
# Checks a container image of the server: tests/image.sh IMAGE
# Needs docker and jq. jfk.flac is from John F. Kennedy's inaugural address (1961), in the public domain.
set -u
image=$1 name=tinyasr-test-$$ failed=0
cd "$(dirname "$0")"
trap 'docker rm -f $name >/dev/null 2>&1' EXIT

check() { # what, got, wanted
    if [ "$2" = "$3" ]; then echo "ok    $1"; else echo "FAIL  $1: got '$2', wanted '$3'"; failed=1; fi
}
inside() { docker exec "$name" "$@"; }
transcribe() { inside curl -sS -m 120 http://127.0.0.1:8000/v1/audio/transcriptions -F response_format=text "$@"; }

docker run -d --name $name --network none --read-only --tmpfs /tmp -v "$PWD/jfk.flac:/jfk.flac:ro" "$image" --max-loaded 1 >/dev/null || exit 1
for _ in $(seq 60); do inside curl -fs http://127.0.0.1:8000/health >/dev/null 2>&1 && break; sleep 0.5; done
check "runs as a non-root user" "$(inside id -un)" nobody

for format in flac wav mp3 m4a webm; do
    inside ffmpeg -v error -y -i /jfk.flac /tmp/a.$format
    given=$(transcribe -F file=@/tmp/a.$format -F model=tinyasr -F language=en)
    detected=$(transcribe -F file=@/tmp/a.$format -F model=tinyasr)
    check "$format, language given" "$(grep -ic 'what your country can do for you' <<<"$given")" 1
    check "$format, language detected" "$detected" "$given"
done

models=$(inside curl -s http://127.0.0.1:8000/v1/models | jq -r '.data[].id | select(. != "tinyasr")')
check "models listed" "$(wc -w <<<"$models" | tr -d ' ')" 37
for model in $models; do
    code=$(transcribe -o /dev/null -w '%{http_code}' -F file=@/jfk.flac -F model="$model")
    [ "$code" = 200 ] || check "model $model answers" "$code" 200
done
echo "      every listed model was tried"

for _ in $(seq 40); do
    health=$(docker inspect -f '{{.State.Health.Status}}' $name)
    [ "$health" = starting ] || break
    sleep 1
done
check "health check" "$health" healthy
start=$SECONDS
docker stop $name >/dev/null
check "stops within 3 seconds" "$((SECONDS - start <= 3))" 1
check "exit code" "$(docker inspect -f '{{.State.ExitCode}}' $name)" 0
[ $failed = 0 ] || docker logs --tail 50 $name
exit $failed
