"""Pack a trusted prepared RustSearch context into a single-platform OCI archive."""
import argparse
import hashlib
import io
import json
from pathlib import Path
import struct
import tarfile


def digest(data):
    return 'sha256:' + hashlib.sha256(data).hexdigest()


def encode(obj):
    return json.dumps(obj, sort_keys=True, separators=(',', ':')).encode()


def archive(entries):
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode='w', format=tarfile.USTAR_FORMAT) as tar:
        for name, payload, mode, owner in entries:
            entry = tarfile.TarInfo(name)
            entry.mode = mode
            entry.uid = entry.gid = owner
            if payload is None:
                entry.type = tarfile.DIRTYPE
                tar.addfile(entry)
            else:
                entry.size = len(payload)
                tar.addfile(entry, io.BytesIO(payload))
    return buf.getvalue()


def read(path):
    if path.is_symlink() or not path.is_file() or not 0 < path.stat().st_size <= 64 * 1024**2:
        raise SystemExit(f'Invalid input: {path}')
    return path.read_bytes()


def validate(binary, arch):
    if (len(binary) < 64 or binary[:6] != b'\x7fELF\x02\x01'
            or int.from_bytes(binary[18:20], 'little') != {'amd64': 62, 'arm64': 183}[arch]):
        raise SystemExit('Expected a matching Linux ELF64 executable')
    offset, = struct.unpack_from('<Q', binary, 32)
    size, count = struct.unpack_from('<HH', binary, 54)
    if size != 56 or not count or offset + size * count > len(binary):
        raise SystemExit('Invalid ELF program headers')
    if any(struct.unpack_from('<I', binary, offset + i * size)[0] == 3 for i in range(count)):
        raise SystemExit('Unexpected ELF interpreter')


def pack(arch, context, output):
    binary = read(context / 'rustsearch')
    validate(binary, arch)
    files = [('rustsearch', binary, 0o755, 0), ('licenses', None, 0o755, 0)]
    for name in ['LICENSE', 'THIRD-PARTY-NOTICES.txt']:
        files.append(('licenses/' + name, read(context / name), 0o644, 0))
    files.extend([('var', None, 0o755, 0), ('var/lib', None, 0o755, 0),
                  ('var/lib/rustsearch', None, 0o755, 65532),
                  ('var/lib/rustsearch/data', None, 0o755, 65532),
                  ('var/lib/rustsearch/data/.keep', b'', 0o644, 65532)])
    blobs = []

    def blob(kind, data):
        sha = digest(data)
        blobs.append(('blobs/' + sha.replace(':', '/'), data, 0o644, 0))
        return {'digest': sha, 'size': len(data), 'mediaType': 'application/vnd.oci.image.' + kind}

    layer = blob('layer.v1.tar', archive(files))
    platform = {'architecture': arch, 'os': 'linux'}
    config = blob('config.v1+json', encode({
        **platform, 'rootfs': {'type': 'layers', 'diff_ids': [layer['digest']]},
        'config': {
            'User': '65532:65532', 'Entrypoint': ['/rustsearch'], 'StopSignal': 'SIGINT',
            'Cmd': ['--data', '/var/lib/rustsearch/data', '--bind', '127.0.0.1:9200'],
            'Labels': {'org.opencontainers.image.title': 'RustSearch',
                       'org.opencontainers.image.source': 'https://github.com/binadit/RustSearch',
                       'org.opencontainers.image.licenses': 'Apache-2.0'}}}))
    manifest = blob('manifest.v1+json', encode({
        'schemaVersion': 2, 'mediaType': 'application/vnd.oci.image.manifest.v1+json',
        'config': config, 'layers': [layer]}))
    tag = 'localhost/rustsearch:offline-' + manifest['digest'][7:19]
    manifest.update(platform=platform, annotations={'org.opencontainers.image.ref.name': tag})
    data = archive([('oci-layout', encode({'imageLayoutVersion': '1.0.0'}), 0o644, 0),
                    ('index.json', encode({'schemaVersion': 2, 'manifests': [manifest]}), 0o644, 0),
                    *blobs])
    with output.open('xb') as handle:
        handle.write(data)
    print(json.dumps({'tag': tag, 'manifest': manifest['digest'], 'archive': digest(data),
                      'binary': digest(binary)}))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('arch', choices=['amd64', 'arm64'])
    parser.add_argument('context', type=Path)
    parser.add_argument('output', type=Path)
    pack(**vars(parser.parse_args()))
