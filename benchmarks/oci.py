"""Verify an offline OCI image without starting a daemon."""
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile

root = Path(__file__).resolve().parents[1]
context = Path(sys.argv[1]).resolve()

def checksum(data):
    return 'sha256:' + hashlib.sha256(data).hexdigest()

with tempfile.TemporaryDirectory() as work:
    def build(path, arch='amd64', ok=True):
        result = subprocess.run([sys.executable, root / 'packaging/oci.py', arch, context, path],
                                capture_output=True, check=False)
        if ok:
            result.check_returncode()
            return json.loads(result.stdout)
        assert result.returncode != 0

    first = Path(work) / 'one.tar'
    second = Path(work) / 'two.tar'
    build(first, 'arm64', False)
    assert not first.exists()
    evidence = build(first)
    assert evidence == build(second)
    build(first, ok=False)
    assert first.read_bytes() == second.read_bytes()
    assert checksum(first.read_bytes()) == evidence['archive']
    with tarfile.open(first) as image:
        def read(name):
            return image.extractfile(name).read()

        def blob(desc):
            data = read('blobs/sha256/' + desc['digest'].split(':')[1])
            assert len(data) == desc['size'] and checksum(data) == desc['digest']
            return data

        assert json.loads(read('oci-layout')) == {'imageLayoutVersion': '1.0.0'}
        ref, = json.loads(read('index.json'))['manifests']
        assert ref['digest'] == evidence['manifest']
        assert ref['annotations']['org.opencontainers.image.ref.name'] == evidence['tag']
        manifest = json.loads(blob(ref))
        config = json.loads(blob(manifest['config']))
        assert config['architecture'] == 'amd64' and config['os'] == 'linux'
        assert config['config']['User'] == '65532:65532'
        assert config['config']['Entrypoint'] == ['/rustsearch']
        assert config['config']['Cmd'] == ['--data', '/var/lib/rustsearch/data', '--bind', '127.0.0.1:9200']
        assert config['config']['StopSignal'] == 'SIGINT'
        layer, = manifest['layers']
        assert config['rootfs']['diff_ids'] == [layer['digest']]
        layer_path = Path(work) / 'layer.tar'
        layer_path.write_bytes(blob(layer))
        with tarfile.open(layer_path) as files:
            assert {f.name for f in files if f.isfile()} == {
                'rustsearch', 'licenses/LICENSE', 'licenses/THIRD-PARTY-NOTICES.txt',
                'var/lib/rustsearch/data/.keep'}
            for name in ['rustsearch', 'licenses/LICENSE', 'licenses/THIRD-PARTY-NOTICES.txt']:
                assert files.extractfile(name).read() == (context / Path(name).name).read_bytes()
            assert files.getmember('rustsearch').mode == 0o755
            state = files.getmember('var/lib/rustsearch/data')
            assert state.isdir() and state.uid == state.gid == 65532
    print(json.dumps(evidence, sort_keys=True))
