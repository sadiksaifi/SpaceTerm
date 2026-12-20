"""Check that brand generation keeps assets/brand and its manifest consistent."""

import json
import shutil
import struct
import tempfile
import unittest
from pathlib import Path

from spaceterm_tasks import ROOT, TaskError, brand


def fake_renderers():
    """Deterministic stand-ins for resvg, ictool, tiffutil and fonttools."""
    return brand.Renderers(
        rasterize=lambda drawing, width, height: f"{width}x{height}:{drawing}".encode(),
        # The render records every artwork file Icon Composer was handed, not only the layers
        # the document names, since ictool reads the whole document folder.
        icon_composer=lambda document, platform, rendition, size: json.dumps(
            {
                "render": [platform, rendition, size],
                "artwork": {
                    path.name: path.read_text() for path in sorted((document / "Assets").iterdir())
                },
            }
        ).encode(),
        hidpi_tiff=lambda standard, retina: standard + retina,
        outline=lambda root, palettes: "<svg/>",
    )


class BrandGenerationTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.root)
        for path in brand.SOURCES:
            (self.root / path).parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(
            ROOT / brand.DOCUMENT / "icon.json", self.root / brand.DOCUMENT / "icon.json"
        )
        for path in (brand.GENERATOR, brand.WORDMARK_FONT, brand.TAGLINE_FONT):
            (self.root / path).write_bytes(path.name.encode())
        (self.root / brand.BRAND / "README.md").write_text("Brand\n")
        brand.generate(self.root, fake_renderers())

    def test_check_accepts_a_freshly_generated_tree(self):
        brand.check(self.root)

    def test_check_rejects_an_edited_output(self):
        (self.root / brand.BRAND / "logo/spaceterm-glyph.svg").write_text("<svg/>")
        with self.assertRaises(TaskError):
            brand.check(self.root)

    def test_check_rejects_an_edited_source(self):
        document = self.root / brand.DOCUMENT / "icon.json"
        document.write_text(document.read_text().replace("1.00000", "0.90000", 1))
        with self.assertRaises(TaskError):
            brand.check(self.root)

    def test_check_rejects_a_file_generation_did_not_write(self):
        (self.root / brand.BRAND / "macos/stray.png").write_bytes(b"png")
        with self.assertRaises(TaskError):
            brand.check(self.root)

    def test_generation_removes_files_it_no_longer_writes(self):
        retired = self.root / brand.BRAND / "ipados/appearances/Default.png"
        retired.parent.mkdir(parents=True)
        retired.write_bytes(b"png")
        recorded = json.loads((self.root / brand.MANIFEST).read_text())
        recorded["outputs"]["ipados/appearances/Default.png"] = "0" * 64
        (self.root / brand.MANIFEST).write_text(json.dumps(recorded))

        brand.generate(self.root, fake_renderers())

        self.assertFalse(retired.parent.parent.exists())
        brand.check(self.root)

    def test_icon_composer_renders_only_the_artwork_generation_wrote(self):
        document = self.root / brand.DOCUMENT
        # A layer file an earlier design left behind, still on disk when generation runs.
        (document / "Assets" / "Orbits.svg").write_text("<svg/>")

        brand.generate(self.root, fake_renderers())

        generated = {
            layer["image-name"]: (document / "Assets" / layer["image-name"]).read_text()
            for group in json.loads((document / "icon.json").read_text())["groups"]
            for layer in group["layers"]
        }
        for appearance in ("macos/appearances/TintedDark.png", "watchos/AppIcon-1088.png"):
            rendered = json.loads((self.root / brand.BRAND / appearance).read_bytes())
            self.assertEqual(rendered["artwork"], generated)

    def test_generation_rejects_an_icon_document_with_more_than_four_groups(self):
        source = self.root / brand.DOCUMENT / "icon.json"
        document = json.loads(source.read_text())
        while len(document["groups"]) <= brand.ICON_GROUP_LIMIT:
            document["groups"].append({"layers": []})
        source.write_text(json.dumps(document))

        with self.assertRaisesRegex(TaskError, "more than 4 groups"):
            brand.generate(self.root, fake_renderers())

    def test_flat_surfaces_show_the_glow_where_the_icon_document_shows_it(self):
        light_tile = self.root / brand.BRAND / "logo/spaceterm-icon.svg"
        dark_tile = self.root / brand.BRAND / "logo/spaceterm-icon-dark.svg"
        self.assertNotIn("radialGradient", light_tile.read_text())
        self.assertIn("radialGradient", dark_tile.read_text())

        # The document decides, not the appearance: show the glow in light and hide it in dark.
        source = self.root / brand.DOCUMENT / "icon.json"
        document = json.loads(source.read_text())
        glow = next(
            layer
            for group in document["groups"]
            for layer in group["layers"]
            if layer["name"] == "Glow"
        )
        glow["hidden-specializations"] = [
            {"value": False},
            {"appearance": "dark", "value": True},
        ]
        source.write_text(json.dumps(document))

        brand.generate(self.root, fake_renderers())

        self.assertIn("radialGradient", light_tile.read_text())
        self.assertNotIn("radialGradient", dark_tile.read_text())


class IcoTests(unittest.TestCase):
    def test_ico_lists_every_image_with_its_size_and_location(self):
        images = [(16, b"a" * 10), (32, b"b" * 20), (256, b"c" * 30)]
        data = brand.ico(images)

        reserved, kind, count = struct.unpack_from("<HHH", data)
        self.assertEqual((reserved, kind, count), (0, 1, 3))
        for index, (size, png) in enumerate(images):
            width, height, _, _, planes, bits, length, offset = struct.unpack_from(
                "<BBBBHHII", data, 6 + 16 * index
            )
            # A stored dimension of 0 means 256 pixels.
            self.assertEqual((width or 256, height or 256), (size, size))
            self.assertEqual((planes, bits), (1, 32))
            self.assertEqual(data[offset : offset + length], png)


if __name__ == "__main__":
    unittest.main()
