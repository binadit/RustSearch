#!/usr/bin/env bash
# Run on a trusted Linux build host. stdin is a preverified tar bundle.
set -euo pipefail
case "${1:-}" in
  smoke|100k|1m) duration=900 ;;
  10m|25m|50m) duration=14400 ;;
  *) echo 'Select smoke, 100k, 1m, 10m, 25m or 50m' >&2; exit 1 ;;
esac
[[ $EUID == 0 ]] || exit 1
quota=200%
if [[ $# == 3 && $2 == --refresh-ab && $3 == --four-cpu && ( $1 == smoke || $1 == 1m ) ]]; then
  quota=400%
elif [[ $# != 1 ]]; then
  [[ $# == 2 && $2 == --refresh-ab && ( $1 == smoke || $1 == 1m ) ]] || exit 1
fi
# The inner shell must expand these variables inside the isolated unit.
# shellcheck disable=SC2016
exec systemd-run --quiet --wait --collect --pipe \
  -p DynamicUser=yes -p PrivateNetwork=yes -p PrivateDevices=yes \
  -p ProtectSystem=strict -p ProtectHome=yes -p NoNewPrivileges=yes \
  -p TemporaryFileSystem=/run/rsbench:rw,size=48G,mode=1777 \
  -p MemoryMax=20G -p MemoryHigh=16G -p MemorySwapMax=0 \
  -p TasksMax=256 -p CPUQuota="$quota" -p Nice=10 -p RuntimeMaxSec="$duration" \
  -p TimeoutStopSec=15s -p KillMode=control-group \
  /bin/bash -euc '
    umask 077
    test "$EUID" != 0
    export TMPDIR=/run/rsbench
    cd "$TMPDIR"
    test "$(stat -f -c %T .)" = tmpfs
    mkdir inputs
    cd inputs
    tar -xf - --no-same-owner
    sha256sum --quiet -c SHA256SUMS
    mkdir java node os
    tar -xzf jre.tar.gz --strip-components=1 -C java
    tar -xJf node.tar.xz --strip-components=1 -C node
    tar -xzf os.tar.gz -C os
    export OPENSEARCH_DIST="$PWD/os" OPENSEARCH_JAVA_HOME="$PWD/java"
    node/bin/node --version
    java/bin/java -version
    sha256sum target/release/rustsearch benchmarks/*.mjs
    exec node/bin/node benchmarks/million.mjs --fifty-million "--isolated-$1" "${@:2}"
  ' isolated "$@"
