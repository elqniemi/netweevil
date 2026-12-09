#!/usr/bin/env python3
import tempfile
import unittest
from pathlib import Path

import gen_llms_txt

MKDOCS = """\
site_name: Demo
site_description: A demo site.
site_url: https://example.org/demo/

nav:
  - Home: index.md
  - Guides:
      - Street routing:
          - Routing: guides/routing.md
      - Research:
          - Benchmarking: guides/bench.md
  - Reference:
      - API reference: api/reference.md
  - Project:
      - Roadmap: project/roadmap.md
"""


class GenLlmsTxtTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        root = Path(self.tmp.name)
        (root / "mkdocs.yml").write_text(MKDOCS)
        pages = {
            "index.md": "# Demo\n\nDemo runs locally. It has\ntwo lines.\n\n<div class=\"grid\" markdown>\n\n- :material-map:{ .lg } Card\n\n</div>\n",
            "guides/routing.md": "# Routing\n\n```bash\n# not a heading\n```\n\nRoutes go from [A](a.md) to B.\n",
            "guides/bench.md": "# Benchmarking\n\nMeasure things.\n",
            "api/reference.md": "# API\n\n<swagger-ui src=\"openapi.yaml\"/>\n",
            "project/roadmap.md": "# Roadmap\n\nPlans.\n",
        }
        for path, text in pages.items():
            target = root / "docs" / path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(text)
        self.root = root

    def tearDown(self):
        self.tmp.cleanup()

    def test_nav_parser_keeps_sections(self):
        pages = gen_llms_txt.parse_nav(MKDOCS)
        self.assertEqual(pages[0], ((), "Home", "index.md"))
        self.assertEqual(pages[1], (("Guides", "Street routing"), "Routing", "guides/routing.md"))
        self.assertEqual(len(pages), 5)

    def test_index_has_sections_links_and_optional(self):
        llms, _ = gen_llms_txt.generate(self.root)
        self.assertTrue(llms.startswith("# Demo\n\n> A demo site.\n"))
        self.assertIn("## Guides\n\n- [Routing](https://example.org/demo/guides/routing/): Routes go from A to B.", llms)
        self.assertIn("- [Home](https://example.org/demo/): Demo runs locally. It has two lines.", llms)
        optional = llms.split("## Optional")[1]
        self.assertIn("Benchmarking", optional)
        self.assertIn("Roadmap", optional)
        self.assertNotIn("api/reference", llms)

    def test_full_file_has_one_marker_per_page_and_clean_markup(self):
        _, full = gen_llms_txt.generate(self.root)
        self.assertEqual(full.count("<!-- netweevil-docs-page: "), 4)
        self.assertIn("<!-- netweevil-docs-page: guides/routing.md | Routing -->", full)
        self.assertNotIn("<div", full)
        self.assertNotIn(":material-map:", full)
        self.assertIn("- Card", full)
        self.assertIn("# not a heading", full)

    def test_check_mode_reports_stale_files(self):
        self.assertEqual(gen_llms_txt.main(["--root", str(self.root), "--check"]), 1)
        self.assertEqual(gen_llms_txt.main(["--root", str(self.root)]), 0)
        self.assertEqual(gen_llms_txt.main(["--root", str(self.root), "--check"]), 0)

    def test_files_of_the_repository_are_up_to_date(self):
        self.assertEqual(
            gen_llms_txt.main(["--check"]), 0, "run python3 scripts/gen_llms_txt.py after a documentation change"
        )


if __name__ == "__main__":
    unittest.main()
