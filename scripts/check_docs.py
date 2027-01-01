"""Offline checks for the project's Markdown conventions."""

from collections import Counter
from pathlib import Path
import re
import sys
from urllib.parse import unquote, urlsplit

HEADING = re.compile(r"^(#{1,6})\s+(.+?)\s*$")
LINK = re.compile(r"\[([^\[\]]*)\]\(([^()]*)\)")
ENTRY = re.compile(r"^- " + LINK.pattern + r"\s+—\s+\S")
LINE_NUMBER = re.compile(r"(?i)(?:\.[a-z0-9_+-]+:\d+\b|#L\d+\b)")
NAME = re.compile(r"[a-z0-9]+(?:-[a-z0-9]+)*")


def prose(path):
    """Skip fenced examples and comments, retaining original line numbers."""
    fence = None
    comment = False
    for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        if fence:
            if re.fullmatch(fence + r"+\s*", line.lstrip()):
                fence = None
            continue
        if comment:
            if "-->" not in line:
                continue
            line = line.partition("-->")[2]
            comment = False
        while "<!--" in line:
            before, _, after = line.partition("<!--")
            comment = "-->" not in after
            line = before + after.partition("-->")[2]
        opening = re.match(r"^\s*(`{3,}|~{3,})", line)
        if opening:
            fence = opening[1]
        elif line.strip():
            yield number, line.strip()


def headings(lines):
    titles, anchors = [], {}
    for number, line in lines:
        match = HEADING.match(line)
        if not match:
            continue
        title = match[2]
        if match[1] == "#":
            titles.append((number, title))
        slug = re.sub(r"[^\w -]", "", title.lower()).replace(" ", "-")
        anchor = slug
        suffix = 0
        while anchor in anchors:
            suffix += 1
            anchor = f"{slug}-{suffix}"
        anchors[anchor] = title
    return titles, anchors


def check(root):
    root = root.resolve()
    docs = root / "docs"
    plans = docs / "plans"
    errors = []

    def report(path, message, number=1):
        errors.append(f"{path.relative_to(root)}:{number}: {message}")

    files = {root / "README.md", root / "AGENTS.md"}
    if (root / "CLAUDE.md").exists():
        files.add(root / "CLAUDE.md")
    indexes = {}
    for folder in [docs, *sorted(docs.rglob("*"))]:
        if folder.is_relative_to(plans) or not folder.is_dir():
            continue
        index = folder / "README.md"
        files.add(index)
        expected = set()
        for item in folder.iterdir():
            if item in (plans, index):
                continue
            if item.is_dir():
                name = item.name
                expected.add(item / "README.md")
            elif item.suffix.lower() == ".md":
                name = item.stem
                if folder == docs:
                    report(item, "only README.md belongs at the top level of docs")
                files.add(item)
                expected.add(item)
            else:
                continue
            if not NAME.fullmatch(name):
                report(item, "expected a lowercase kebab-case name")
        indexes[index] = expected
        if not expected:
            report(index, "empty section")

    documents = {}
    for path in sorted(files):
        if not path.is_file():
            report(path, "missing document")
            continue
        lines = list(prose(path))
        titles, anchors = headings(lines)
        if len(titles) != 1 or titles[0][0] != lines[0][0]:
            report(path, "start with a single H1")
            continue
        documents[path] = (titles[0][1], anchors, lines)

    for path, (_, _, lines) in documents.items():
        entries, destinations = Counter(), set()
        for number, line in lines:
            if LINE_NUMBER.search(unquote(line)):
                report(path, "remove source line number", number)
            # Inline code may contain literal examples of invalid links.
            plain = re.sub(r"(`+).*?\1", "CODE", line)
            if re.search(r"\]\(|\]\[|^\[[^]]+\]:|<(?:a|img)\s", LINK.sub("", plain), re.I):
                report(path, "use simple inline Markdown links", number)
            for match in LINK.finditer(plain):
                label, href = match.groups()
                try:
                    url = urlsplit(href)
                except ValueError:
                    report(path, f"invalid URL: {href}", number)
                    continue
                if (url.scheme in ("https", "http") and url.netloc) or url.scheme == "mailto":
                    continue
                target = unquote(url.path)
                if not href or url.scheme or url.netloc or target.startswith("/") or "\0" in target:
                    report(path, f"expected a relative link: {href}", number)
                    continue
                dest = (path.parent / target).resolve() if target else path
                destinations.add(dest)
                if dest.is_relative_to(plans):
                    report(path, "link to temporary plans", number)
                elif not dest.is_relative_to(root) or not dest.is_file():
                    report(path, f"missing or invalid file: {href}", number)
                elif dest.suffix.lower() == ".md":
                    if dest in documents:
                        title, anchors, _ = documents[dest]
                    else:
                        titles, anchors = headings(prose(dest))
                        title = titles[0][1] if titles else next(iter(anchors.values()), None)
                    anchor = unquote(url.fragment)
                    if "#" in href and (not anchor or anchor not in anchors):
                        report(path, f"unknown anchor: {href}", number)
                    elif label != (anchors[anchor] if not target and anchor else title):
                        report(path, f"wrong link title: {label} ({href})", number)
                if path in indexes and match.start() == 2 and plain.startswith("- "):
                    if not ENTRY.match(line) or dest not in indexes[path] or url.fragment:
                        report(path, "expected annotated direct child", number)
                    entries[dest] += 1
        if path in indexes:
            for dest in sorted(indexes[path]):
                if entries[dest] != 1:
                    report(path, f"expected one entry for {dest.relative_to(path.parent)}")
            if path.parent != docs and path.parent.parent / "README.md" not in destinations:
                report(path, "missing parent index link")
        elif path.name in ("README.md", "AGENTS.md") and docs / "README.md" not in destinations:
            report(path, "missing docs/README.md link")
    return errors


if __name__ == "__main__":
    problems = check(Path(__file__).resolve().parents[1])
    if problems:
        print("\n".join(problems), file=sys.stderr)
        sys.exit(1)
    print("Documentation checks passed")
