"""Regression cases for the offline documentation checker."""

from pathlib import Path
import tempfile
import unittest

from check_docs import check


class DocumentationTests(unittest.TestCase):
    def setUp(self):
        tree = tempfile.TemporaryDirectory()
        self.addCleanup(tree.cleanup)
        self.root = Path(tree.name)
        for file in ("README.md", "AGENTS.md"):
            self.write(file, "# Harness\n[Документы](docs/README.md)")
        self.write("docs/README.md", "# Документы\n- [Раздел](demo/README.md) — описание")
        self.index = "# Раздел\n[Документы](../README.md)\n- [Звук](sound.md) — VFS"
        self.write("docs/demo/README.md", self.index)
        self.write("docs/demo/sound.md", "# Звук\n## Ввод речи\n## Ввод речи\n")
        self.write("docs/plans/temp/STATUS.md", "[Unfinished](later.md)")
        self.write("src/demo.rs", "")
        self.write("legacy.md", "## Legacy")

    def write(self, name, content):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")

    def test_valid(self):
        self.write("CLAUDE.md", """# Агент
[Звук](docs/demo/sound.md#ввод-речи-1)
[Code](src/demo.rs)
[Legacy](legacy.md)
[Site](https://example.com)
`[Example](broken)`
<!-- [Comment](broken) -->
~~~md
[Example](broken)
~~~
""")
        self.write("docs/demo/sound.md", "# Звук\n[Ввод речи](#ввод-речи)\n## Ввод речи\n## Ввод речи")
        self.assertEqual(check(self.root), [])

    def test_invalid_links(self):
        for link, diagnostic in (
            ("[Name](docs/demo/sound.md)", "wrong link title"),
            ("[Звук](docs/demo/sound.md#неверный)", "unknown anchor"),
            ("[Звук](docs/demo/)", "invalid file"),
            ("[Missing](missing.md)", "invalid file"),
            ("[Missing](https://[)", "invalid URL"),
            ("[Legacy](legacy.md#missing)", "unknown anchor"),
            ("[Unknown](legacy.md)", "wrong link title"),
            ("[Plan](docs/demo/../%70lans/temp/STATUS.md)", "temporary plans"),
            ("[Plan][x]\n[x]: docs/plans/temp/STATUS.md", "inline Markdown"),
            ("[Code](src/demo.rs#L42)", "line number"),
            ("[Code](https://example.org/a.rs#L42-L46)", "line number"),
            ("`src/demo.rs:42`", "line number"),
            ("[Absolute](/docs/README.md)", "relative link"),
        ):
            with self.subTest(link=link):
                self.write("CLAUDE.md", "# Агент\n" + link)
                self.assertIn(diagnostic, "\n".join(check(self.root)))

    def test_structure(self):
        for file, body, diagnostic in (
            ("docs/demo/README.md", self.index.split(" —")[0], "annotated direct child"),
            ("docs/demo/README.md", self.index + "\n- [Звук](sound.md) — VFS", "one entry"),
            ("docs/demo/README.md", self.index.replace("[Документы](../README.md)", ""), "parent"),
            ("docs/demo/sound.md", "# Звук\n# Другой", "single H1"),
            ("docs/demo/sound.md", "", "single H1"),
            ("README.md", "# Harness", "missing docs/README.md"),
        ):
            with self.subTest(file=file):
                original = (self.root / file).read_text(encoding="utf-8")
                self.write(file, body)
                self.assertIn(diagnostic, "\n".join(check(self.root)))
                self.write(file, original)

    def test_orphans_and_missing_indexes(self):
        self.write("docs/stray.md", "# Stray")
        self.write("docs/demo/topic/missing.md", "# Missing")
        self.write("docs/demo/new.md", "# New")
        errors = "\n".join(check(self.root))
        self.assertIn("only README", errors)
        self.assertIn("missing document", errors)
        self.assertIn("one entry for new.md", errors)


if __name__ == "__main__":
    unittest.main()
