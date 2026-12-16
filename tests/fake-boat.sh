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
    exec sh -c "$(printf '%s' "$6" | tail -n +2)"
    ;;
  scp)
    cp "${2#test-worker:/home/user/}" "${3#test-worker:/home/user/}"
    ;;
  usage) echo '{"dollars":0.002}' ;;
  stop) echo stop >> calls ;;
  *) exit 2 ;;
esac
