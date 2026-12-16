#!/bin/sh
set -eu
test "$1" = --no-update
shift
case "$1" in
  new)
    test "$2" = --no-env && test "$3" = --no-snapshots
    echo new >> calls
    if test -n "${FAKE_BOAT_UNKNOWN:-}"; then exit 1; fi
    echo '{"event":"provisioning"}'
    echo '{"event":"ready","id":"test-worker"}'
    ;;
  exec)
    test "$5" = test-worker
    if test -n "${FAKE_DROP_AFTER_TASK:-}" && printf '%s' "$6" | grep -q BURST_INDEX; then
      sh -c "$(printf '%s' "$6" | tail -n +2)"
      exit 255
    fi
    exec sh -c "$(printf '%s' "$6" | tail -n +2)"
    ;;
  scp)
    case "$2" in
      test-worker:*)
        if test -n "${FAKE_FETCH_FAILURE:-}" && test ! -f failed; then
          touch failed
          exit 255
        fi
        if test -n "${FAKE_FETCH_STALL:-}"; then
          touch stalled
          sleep 60
        fi
        ;;
    esac
    cp "${2#test-worker:/home/user/}" "${3#test-worker:/home/user/}"
    ;;
  usage) echo '{"dollars":0.002}' ;;
  stop) echo stop >> calls ;;
  *) exit 2 ;;
esac
