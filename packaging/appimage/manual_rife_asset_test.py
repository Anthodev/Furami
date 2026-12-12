"""Focused closure tests for the RIFE helper corresponding-source asset."""
import hashlib
import importlib.util
import io
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location('furami_test_rife_asset', HERE / 'rife_asset.py')
rife = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(rife)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def license_archive(text):
    stream = io.BytesIO()
    with tarfile.open(fileobj=stream, mode='w:gz') as archive:
        data = text.encode()
        info = tarfile.TarInfo('upstream/LICENSE.txt')
        info.size = len(data)
        archive.addfile(info, io.BytesIO(data))
    return stream.getvalue()


class RifeAssetTests(unittest.TestCase):
    def fixture(self, root):
        recipe = root / 'packaging/rife'
        recipe.mkdir(parents=True)
        for relative in rife.RECIPE_FILES:
            if relative != 'sources.lock':
                (recipe / relative).write_bytes(('recipe ' + relative).encode())
        (root / 'LICENSE').write_bytes(b'furami license')
        (root / 'packaging/appimage').mkdir(parents=True)
        (root / 'packaging/appimage/app-container-build.sh').write_bytes(b'#!/bin/sh\n')
        (root / 'packaging/media').mkdir(parents=True)
        (root / 'packaging/media/stack.lock.json').write_bytes(b'{}\n')
        (root / 'packaging/media/build-apt-closure.json').write_bytes(b'{}\n')
        cache = root / 'cache'
        cache.mkdir()
        upstream = {
            'rife/LICENSE': b'rife license',
            'glslang.tar.gz': license_archive('glslang license'),
            'ncnn.tar.gz': license_archive('ncnn license'),
        }
        lines = []
        for relative, data in upstream.items():
            checksum = sha(data)
            (cache / checksum).write_bytes(data)
            lines.append(f'{checksum} {relative} https://example.invalid/{relative}\n')
        lock = ''.join(lines).encode()
        (recipe / 'sources.lock').write_bytes(lock)
        provider = root / 'provider'
        (provider / 'licenses').mkdir(parents=True)
        (provider / 'sources.lock').write_bytes(lock)
        notices = {
            'furami': 'furami license',
            'glslang': 'glslang license',
            'ncnn': 'ncnn license',
            'rife-ncnn-vulkan': 'rife license',
        }
        for label, text in notices.items():
            (provider / 'licenses' / f'{label}.txt').write_bytes(text.encode())
        # Ignored developer/private files that recursive enumeration must exclude.
        (recipe / '.env').write_bytes(b'SECRET=private-value\n')
        (recipe / '__pycache__').mkdir()
        (recipe / '__pycache__/rife.cpython-313.pyc').write_bytes(b'bytecode')
        return recipe, provider, cache

    def test_allowlist_excludes_private_recipe_files_and_archive_paths(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            recipe, provider, cache = self.fixture(root)
            with patch.object(rife, 'REPO', root), patch.object(rife, 'RECIPE', recipe):
                expected = {'furami/packaging/rife/' + name for name in rife.RECIPE_FILES}
                expected.update({
                    'furami/LICENSE',
                    'furami/packaging/appimage/app-container-build.sh',
                    'furami/packaging/media/stack.lock.json',
                    'furami/packaging/media/build-apt-closure.json',
                })
                self.assertEqual(set(rife.local_inputs()), expected)
                self.assertEqual(set(rife.material_members()), expected)
                self.assertNotIn('furami/packaging/rife/.env', rife.local_inputs())

                materials = root / 'rife-helper-sources.tar'
                rife.create_materials(materials, provider, cache, 1700000000)
                rife.verify_materials(materials)
                with tarfile.open(materials) as archive:
                    names = {member.name for member in archive.getmembers()}
                self.assertFalse(any(name.endswith(('.env', '.pyc')) or '__pycache__' in name
                                     for name in names))
                self.assertIn('furami/packaging/rife/sources.lock', names)
                self.assertIn('furami/packaging/rife/helper.cpp', names)

    def test_verify_rejects_archive_with_injected_private_member(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            recipe, provider, cache = self.fixture(root)
            with patch.object(rife, 'REPO', root), patch.object(rife, 'RECIPE', recipe):
                materials = root / 'rife-helper-sources.tar'
                rife.create_materials(materials, provider, cache, 1700000000)
                with tarfile.open(materials, 'a') as archive:
                    data = b'SECRET=private-value\n'
                    info = tarfile.TarInfo('furami/packaging/rife/.env')
                    info.size = len(data)
                    archive.addfile(info, io.BytesIO(data))
                with self.assertRaisesRegex(ValueError, 'unexpected RIFE material'):
                    rife.verify_materials(materials)

    def test_verify_accepts_zero_padding_and_rejects_trailing_payload(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            recipe, provider, cache = self.fixture(root)
            with patch.object(rife, 'REPO', root), patch.object(rife, 'RECIPE', recipe):
                materials = root / 'rife-helper-sources.tar'
                rife.create_materials(materials, provider, cache, 1700000000)
                with materials.open('ab') as stream:
                    stream.write(b'\0' * 512)
                rife.verify_materials(materials)
                with materials.open('ab') as stream:
                    stream.write(b'concatenated-payload')
                with self.assertRaisesRegex(ValueError, 'nonzero trailing/concatenated'):
                    rife.verify_materials(materials)

    def test_missing_recipe_file_and_symlink_are_rejected_in_both_paths(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            recipe, provider, cache = self.fixture(root)
            materials = root / 'rife-helper-sources.tar'
            with patch.object(rife, 'REPO', root), patch.object(rife, 'RECIPE', recipe):
                missing = recipe / 'helper.cpp'
                saved = missing.read_bytes()
                missing.unlink()
                with self.assertRaisesRegex(ValueError, 'not a regular file'):
                    rife.local_inputs()
                with self.assertRaisesRegex(ValueError, 'not a regular file'):
                    rife.material_members()
                with self.assertRaisesRegex(ValueError, 'not a regular file'):
                    rife.create_materials(materials, provider, cache, 1700000000)
                missing.write_bytes(saved)

                target = root / 'outside-yuv.h'
                target.write_bytes(b'outside')
                symlink = recipe / 'yuv.h'
                symlink.unlink()
                symlink.symlink_to(target)
                with self.assertRaisesRegex(ValueError, 'not a regular file'):
                    rife.local_inputs()
                with self.assertRaisesRegex(ValueError, 'not a regular file'):
                    rife.material_members()
                with self.assertRaisesRegex(ValueError, 'not a regular file'):
                    rife.create_materials(materials, provider, cache, 1700000000)


if __name__ == '__main__':
    unittest.main()
