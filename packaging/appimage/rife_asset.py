"""Identity and corresponding-source closure for the standalone RIFE helper."""

import hashlib
import importlib.util
from pathlib import Path
import re
import struct
import tarfile

REPO = Path(__file__).resolve().parents[2]
RECIPE = REPO / 'packaging/rife'
REPOSITORY = 'Anthodev/furami'
MATERIALS = 'rife-helper-sources.tar'
SOURCES = Path(__file__).resolve().parent / 'sources.py'
LICENSES = ('furami', 'glslang', 'ncnn', 'rife-ncnn-vulkan')
RECIPE_FILES = (
    'CMakeLists.txt', 'README.md', 'build.sh', 'helper.cpp', 'inference.cpp',
    'inference.h', 'sources.lock', 'warp.patch', 'yuv.cpp', 'yuv.h',
)


def name(version):
    return f'Furami-v{version}-Linux-x64-rife-helper'


def digest(stream):
    return hashlib.file_digest(stream, 'sha256').hexdigest()


def identity(path, version):
    if path.is_symlink() or not path.is_file():
        raise ValueError('RIFE helper is not a regular file')
    if not 64 <= path.stat().st_size <= 256 * 1024 * 1024:
        raise ValueError('RIFE helper is outside the supported download size')
    with path.open('rb') as stream:
        header = stream.read(64)
        if (len(header) != 64 or header[:7] != b'\x7fELF\x02\x01\x01'
                or struct.unpack_from('<HH', header, 16) not in ((2, 62), (3, 62))):
            raise ValueError('RIFE helper must be a raw Linux x86-64 ELF')
        stream.seek(0)
        return {'url': f'https://github.com/{REPOSITORY}/releases/download/v{version}/{name(version)}',
                'bytes': path.stat().st_size, 'sha256': digest(stream)}


def recipe_file(relative):
    if relative not in RECIPE_FILES:
        raise ValueError('unsupported RIFE recipe input: ' + relative)
    path = RECIPE / relative
    if path.is_symlink() or not path.is_file():
        raise ValueError('RIFE recipe input is not a regular file: ' + relative)
    return path


def local_inputs():
    files = {'furami/LICENSE': REPO / 'LICENSE',
             'furami/packaging/appimage/app-container-build.sh': REPO / 'packaging/appimage/app-container-build.sh',
             'furami/packaging/media/stack.lock.json': REPO / 'packaging/media/stack.lock.json',
             'furami/packaging/media/build-apt-closure.json': REPO / 'packaging/media/build-apt-closure.json'}
    for relative in RECIPE_FILES:
        files['furami/packaging/rife/' + relative] = recipe_file(relative)
    return files


def source_entries():
    for line in recipe_file('sources.lock').read_text().splitlines():
        if not line or line.startswith('#'):
            continue
        checksum, relative, _ = line.split()
        if (not re.fullmatch(r'[0-9a-f]{64}', checksum) or Path(relative).is_absolute()
                or '..' in Path(relative).parts):
            raise ValueError('invalid RIFE source lock entry')
        yield 'upstream/' + relative, checksum


def material_members():
    return dict(local_inputs())


def create_materials(output, provider, cache, epoch):
    if (provider / 'sources.lock').read_bytes() != recipe_file('sources.lock').read_bytes():
        raise ValueError('RIFE provider source lock differs from checkout')
    paths = local_inputs()
    paths.update({target: cache / checksum for target, checksum in source_entries()})
    paths.update({f'licenses/{label}.txt': provider / 'licenses' / f'{label}.txt' for label in LICENSES})
    with tarfile.open(output, 'w', format=tarfile.PAX_FORMAT) as archive:
        for target, path in sorted(paths.items()):
            if path.is_symlink() or not path.is_file():
                raise ValueError('RIFE material not a regular file: ' + target)
            with path.open('rb') as stream:
                if stream.read(4) == b'\x7fELF':
                    raise ValueError('RIFE binary cannot be shipped in materials: ' + target)
                stream.seek(0)
                info = tarfile.TarInfo(target)
                info.size = path.stat().st_size
                info.mtime = epoch
                info.mode = 0o755 if path.stat().st_mode & 0o111 and target.startswith('furami/') else 0o644
                archive.addfile(info, stream)
    verify_materials(output)


_tar_footer = None


def verify_tar_footer(archive, name):
    global _tar_footer
    if _tar_footer is None:
        spec = importlib.util.spec_from_file_location('furami_rife_sources', SOURCES)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        _tar_footer = module.verify_tar_footer
    _tar_footer(archive, name)


def archive_license(stream):
    with tarfile.open(fileobj=stream, mode='r|gz') as archive:
        for member in archive:
            parts = Path(member.name).parts
            if len(parts) == 2 and parts[1] == 'LICENSE.txt' and member.isfile():
                with archive.extractfile(member) as license_file:
                    return digest(license_file)
    raise ValueError('RIFE dependency archive has no root LICENSE.txt')


def verify_materials(path):
    expected = dict(source_entries())
    for target, source in local_inputs().items():
        with source.open('rb') as stream:
            expected[target] = digest(stream)
    notices = {f'licenses/{label}.txt' for label in LICENSES}
    notice_hashes = {}
    seen = set()
    with tarfile.open(path, 'r:') as archive:
        for member in archive:
            target = member.name
            if (not member.isfile() or target in seen or target not in expected.keys() | notices
                    or member.size == 0):
                raise ValueError('unexpected RIFE material: ' + target)
            seen.add(target)
            with archive.extractfile(member) as stream:
                if stream.read(4) == b'\x7fELF':
                    raise ValueError('RIFE binary cannot be shipped in materials: ' + target)
                if target in expected:
                    stream.seek(0)
                    if digest(stream) != expected[target]:
                        raise ValueError('RIFE material hash mismatch: ' + target)
                if target in notices:
                    stream.seek(0)
                    notice_hashes[target] = digest(stream)
        verify_tar_footer(archive, path.name)
        if seen != expected.keys() | notices:
            raise ValueError('RIFE source or license material missing')
        notice_sources = {
            'licenses/furami.txt': expected['furami/LICENSE'],
            'licenses/rife-ncnn-vulkan.txt': expected['upstream/rife/LICENSE'],
        }
        for label in ('glslang', 'ncnn'):
            with archive.extractfile(f'upstream/{label}.tar.gz') as stream:
                notice_sources[f'licenses/{label}.txt'] = archive_license(stream)
        if notice_hashes != notice_sources:
            raise ValueError('RIFE notices differ from the distributed source licenses')
