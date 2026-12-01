"""Regression checks for .crate entry files and the complete gzip stream."""

import gzip
import io
from pathlib import Path
import tarfile
import tempfile
import unittest

from check_package import check_archive


class PackageArchiveTests(unittest.TestCase):
    ROOT = "test-kit-0.2.0"
    ENTRIES = {"Cargo.toml", "src/lib.rs", "build.rs"}

    def archive(self, missing=None):
        output = io.BytesIO()
        with tarfile.open(fileobj=output, mode="w") as archive:
            for name in sorted(self.ENTRIES - {missing}):
                data = name.encode("utf-8")
                member = tarfile.TarInfo(f"{self.ROOT}/{name}")
                member.size = len(data)
                archive.addfile(member, io.BytesIO(data))
        return gzip.compress(output.getvalue())

    def verify(self, content):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / f"{self.ROOT}.crate"
            path.write_bytes(content)
            check_archive(path, {}, check_assets=True)

    def test_required_regular_files(self):
        self.verify(self.archive())
        for name in self.ENTRIES:
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, f"missing {name}"):
                self.verify(self.archive(missing=name))

    def test_gzip_truncation_crc_and_isize(self):
        content = self.archive()
        for index, message in [(-8, "CRC check failed"), (-4, "Incorrect length")]:
            damaged = bytearray(content)
            damaged[index] ^= 1
            with self.subTest(index=index), self.assertRaisesRegex(ValueError, message):
                self.verify(damaged)
        with self.assertRaisesRegex(ValueError, rf"{self.ROOT}\.crate: invalid archive:"):
            self.verify(content[:-8])
        with self.assertRaisesRegex(ValueError, rf"{self.ROOT}\.crate: invalid archive:"):
            self.verify(content[:len(content) // 2])
