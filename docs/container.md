# Run RustSearch in a local Linux container

RustSearch is designed as an alternative to OpenSearch for local full-text search.

The [Dockerfile](../Dockerfile) packages one statically linked Linux executable, the Apache license, third-party notices and an empty data directory. It starts as UID and GID `65532` and uses `SIGINT` for graceful shutdown. The image starts from `scratch` and contains no shell, package manager or HTTP client.

## Build from the current checkout

Use Bash, Python 3, `file`, Cargo and the [release toolchain](../packaging/build.sh). The tested versions were Rust 1.98.1, cargo-zigbuild 0.23.4 and Zig 0.16.0. Install the Rust standard library for the Linux musl target you select. Choose the architecture of the **Docker daemon**. For ARM64 use `arm64` and `aarch64-unknown-linux-musl`. For x86-64 use `amd64` and `x86_64-unknown-linux-musl`.

From the repository root, prepare a dedicated build directory and pass it to Docker.

```sh
arch=arm64
context=$(bash benchmarks/container.sh prepare "$arch")
docker build --network=none --pull=false --platform "linux/$arch" -t rustsearch:local "$context"
docker run --rm --network=none rustsearch:local --version
```

The [preparation script](../benchmarks/container.sh) uses the committed Cargo lockfile, checks the executable format and generates dependency notices. It prints a unique directory under `target/container/`. The checkout itself is never sent to the Docker daemon. With dependencies already cached, set `CARGO_NET_OFFLINE=true` before the preparation command to prevent Cargo downloads. Image assembly requires no registry access. Record the source revision, target, toolchain versions and binary digest to identify a build. Image metadata can vary by builder.

## Start with a private network

Use a fresh named volume. Docker initializes it from the image directory with the expected ownership. The volume survives container removal. For a bind mount, provide an empty directory writable by the mapped UID and GID. Keep the data and any authentication file outside the build context.

```sh
docker volume create rustsearch-demo-data
docker run -d --name rustsearch-demo --network=none --read-only \
  --cap-drop=ALL --security-opt=no-new-privileges \
  --mount type=volume,source=rustsearch-demo-data,target=/var/lib/rustsearch/data \
  rustsearch:local
docker logs rustsearch-demo
```

RustSearch listens on `127.0.0.1:9200` **inside the container**. Publishing a bridge port with `-p` cannot reach that listener. Run a trusted client in the same network namespace. For example, with a locally available curl image whose entrypoint is curl, set `CURL_IMAGE` to its name and run the following.

```sh
docker run --rm --pull=never --network=container:rustsearch-demo \
  "$CURL_IMAGE" -fsS http://127.0.0.1:9200/healthz
docker stop rustsearch-demo
```

On native Linux, `--network=host` instead allows host processes to reach the loopback listener. Only use that mode on a trusted host. Anyone with access to that loopback interface can modify data by default. To enable [bearer authentication](../README.md#control-local-access), mount a regular mode-0600 file readable by UID 65532, read-only, at `/run/keys`. Supply `--data /var/lib/rustsearch/data --auth-file /run/keys` after the image name. Custom arguments replace the entire default command.

## Optional isolated smoke test

On a disposable native Linux host with local rootful Docker or Podman, Bash, curl and `nsenter`, run the check against a prepared directory matching the host architecture. Review the script before invoking it with host privileges. The test enters the container's network namespace for HTTP requests. The search process itself runs without root privileges.

```sh
# Docker
sudo bash benchmarks/container.sh check "$context"
# Podman
sudo env RUSTSEARCH_CONTAINER_ENGINE=podman bash benchmarks/container.sh check "$context"
```

The check uses a random local image tag and fresh volume, verifies the configured user, starts with networking disabled and a read-only root filesystem, writes a document, stops cleanly, restarts and searches for the saved document. It removes its own container, volume and image tag on exit. This test passed on ARM64 with Docker 26.1.5 and on native x86-64 Linux with Podman 6.1.4. The Podman test uses a local engine, disables pulls and builds a Docker-format image. Docker on x86-64 and Podman on ARM64 remain unverified.

## Offline OCI archive

Prepare a trusted x86-64 context as above. The Python packer writes a new, uncompressed, single-platform archive without a daemon. Only the executable, license, dependency notices and empty state layout enter the layer. The test packs the same inputs twice, verifies identical bytes, checks all blob digests and rejects a wrong architecture and output replacement.

```sh
context=$(bash benchmarks/container.sh prepare amd64)
python3 benchmarks/oci.py "$context"
python3 packaging/oci.py amd64 "$context" rustsearch.oci.tar > image.json
sha256sum rustsearch.oci.tar
```

Record the source revision alongside image.json. On macOS use `shasum -a 256`. Compare the SHA-256 of the entire tar with the trusted producer's `archive` value **before** loading. The `manifest` digest identifies the internal image. Neither digest authenticates the producer. Only transfer trusted builds. Identical packaging assumes identical input files.

On an isolated native x86-64 Linux host with Podman, use the tag and manifest from the trusted build output. The check uses a fresh temporary VFS store, compares the loaded manifest and repeats the non-root write and restart test above. It removes its test store at exit.

```sh
tag=$(python3 -c 'import json; print(json.load(open("image.json"))["tag"])')
manifest=$(python3 -c 'import json; print(json.load(open("image.json"))["manifest"])')
sudo env RUSTSEARCH_CONTAINER_ENGINE=podman bash benchmarks/container.sh check-import rustsearch.oci.tar "$tag" "$manifest"
# Optional persistent import into your own local store
podman load -i rustsearch.oci.tar
podman run --pull=never --rm --network=none "$tag" --version
```

The isolated import passed with Podman 6.1.4 on Linux x86-64. ARM64 archive import and Docker loading of this OCI layout remain unverified. This locally generated image is separate from the published native binary archives. No registry upload is required.
