#!/usr/bin/env python3
"""Generate docs/llms.txt and docs/llms-full.txt from the MkDocs site source.

llms.txt is an index of the documentation for language models
(https://llmstxt.org): a title, a summary and one link per page.
llms-full.txt holds every page in one Markdown file.

The docs site serves both files. `netweevil api serve` serves them at
/llms.txt and /llms-full.txt, and the MCP server serves the pages as
resources. Both are compiled into the executable, so run this script after a
change to the docs or to the `nav` of mkdocs.yml:

    python3 scripts/gen_llms_txt.py
    python3 scripts/gen_llms_txt.py --check   # exit code 1 when a file is stale

The script uses only the Python standard library.
"""

import argparse
import re
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent

# The line that starts a page in llms-full.txt. The MCP server splits the
# file on it; keep it in step with crates/mcp/src/docs.rs.
PAGE_MARKER = "<!-- netweevil-docs-page: {path} | {title} -->"

# Pages that carry no text of their own (an embedded API viewer, an included
# file) or that do not help to use the product.
SKIPPED_PAGES = {"api/reference.md", "project/changelog.md"}
# Sections that a reader can skip when the context is short.
OPTIONAL_SECTIONS = {"Project", "Research"}

INTRO = """\
NetWeevil runs on one computer and uses local data only. An AI agent can use it in three ways:

- The MCP server: `netweevil mcp serve` (stdio) or the `/mcp` endpoint of `netweevil api serve` (Streamable HTTP). It has task-level tools for routes, travel matrices, service areas, transit trips and the other analyses. Start with the tool `describe_workspace`.
- The HTTP API: JSON over HTTP, described by the OpenAPI document at `/openapi.yaml` of a running service.
- The `netweevil` command-line interface: every analysis prints one JSON document with `--output json`.

Coordinates are WGS84 in `[lon, lat]` order. Distances are in metres and times are in seconds unless a field name says otherwise. There is no geocoder: requests take coordinates, not addresses.
"""


def parse_scalar(mkdocs_text, key):
    match = re.search(rf"^{key}:\s*(.+)$", mkdocs_text, re.MULTILINE)
    return match.group(1).strip().strip("'\"") if match else ""


def parse_nav(mkdocs_text):
    """Returns the nav as a list of (section_path, title, page_path).

    `section_path` is a tuple of the section titles above the page. The
    parser reads only the subset of YAML that the `nav` block uses: nested
    lists of single-key mappings.
    """
    lines = mkdocs_text.splitlines()
    try:
        start = next(i for i, line in enumerate(lines) if line.rstrip() == "nav:")
    except StopIteration:
        raise SystemExit("mkdocs.yml has no `nav:` block")
    pages = []
    stack = []  # (indent, title)
    for line in lines[start + 1 :]:
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        if not line.startswith(" "):
            break
        match = re.match(r"^(\s*)-\s+(.*)$", line)
        if not match:
            raise SystemExit(f"unsupported nav line: {line!r}")
        indent = len(match.group(1))
        entry = match.group(2).strip()
        while stack and stack[-1][0] >= indent:
            stack.pop()
        if ":" in entry:
            title, _, value = entry.partition(":")
            title = title.strip().strip("'\"")
            value = value.strip().strip("'\"")
        else:
            title, value = "", entry.strip("'\"")
        sections = tuple(name for _, name in stack)
        if value:
            pages.append((sections, title, value))
        else:
            stack.append((indent, title))
    return pages


FENCE = re.compile(r"^\s*(```|~~~)")


def clean_markdown(text):
    """Drops the markup that only the HTML site understands."""
    out = []
    in_fence = False
    for line in text.splitlines():
        if FENCE.match(line):
            in_fence = not in_fence
        if not in_fence:
            stripped = line.strip()
            if re.fullmatch(r"</?div[^>]*>", stripped):
                continue
            line = re.sub(r":(material|octicons|fontawesome)-[a-z0-9-]+:(\{[^}]*\})?\s*", "", line)
            line = re.sub(r"\s*\{\s*[.#][^}]*\}", "", line)
        out.append(line.rstrip())
    cleaned = "\n".join(out).strip()
    return re.sub(r"\n{3,}", "\n\n", cleaned) + "\n"


def first_paragraph(markdown, limit=220):
    """The first paragraph of prose after the page title, on one line."""
    paragraph = []
    in_fence = False
    for line in markdown.splitlines():
        if FENCE.match(line):
            in_fence = not in_fence
            continue
        stripped = line.strip()
        if in_fence or stripped.startswith(("#", "|", "!", "<", "-", "*", "=", ">")):
            if paragraph:
                break
            continue
        if not stripped:
            if paragraph:
                break
            continue
        paragraph.append(stripped)
    text = " ".join(paragraph)
    text = re.sub(r"\[([^\]]+)\]\([^)]*\)", r"\1", text)
    if len(text) > limit:
        cut = text[:limit]
        end = max(cut.rfind(". "), cut.rfind("; "))
        text = cut[: end + 1] if end > limit // 2 else cut.rsplit(" ", 1)[0] + " ..."
    return text


def page_url(site_url, page_path):
    path = re.sub(r"(^|/)index\.md$", r"\1", page_path)
    path = re.sub(r"\.md$", "/", path)
    return site_url.rstrip("/") + "/" + path


def generate(repo_root):
    """Returns (llms_txt, llms_full_txt)."""
    mkdocs_text = (repo_root / "mkdocs.yml").read_text(encoding="utf-8")
    site_name = parse_scalar(mkdocs_text, "site_name") or "Documentation"
    description = parse_scalar(mkdocs_text, "site_description")
    site_url = parse_scalar(mkdocs_text, "site_url")
    pages = []
    for sections, title, path in parse_nav(mkdocs_text):
        if path in SKIPPED_PAGES or not path.endswith(".md"):
            continue
        source = repo_root / "docs" / path
        if not source.is_file():
            raise SystemExit(f"nav page {path} does not exist under docs/")
        markdown = clean_markdown(source.read_text(encoding="utf-8"))
        pages.append((sections, title or path, path, markdown))

    index = [f"# {site_name}", "", f"> {description}", "", INTRO.rstrip(), ""]
    index.append(
        f"All pages in one file: [llms-full.txt]({site_url.rstrip('/')}/llms-full.txt). "
        f"API description: [openapi.yaml]({site_url.rstrip('/')}/api/openapi.yaml)."
    )
    groups = {}
    for sections, title, path, markdown in pages:
        top = sections[0] if sections else "Start"
        group = "Optional" if top in OPTIONAL_SECTIONS or (sections[1:] and sections[1] in OPTIONAL_SECTIONS) else top
        groups.setdefault(group, []).append((title, path, markdown))
    ordered = [name for name in groups if name != "Optional"] + (["Optional"] if "Optional" in groups else [])
    for group in ordered:
        index += ["", f"## {group}", ""]
        for title, path, markdown in groups[group]:
            note = first_paragraph(markdown)
            link = f"- [{title}]({page_url(site_url, path)})"
            index.append(f"{link}: {note}" if note else link)
    llms_txt = "\n".join(index) + "\n"

    full = [f"# {site_name}", "", f"> {description}", "", INTRO.rstrip(), ""]
    for sections, title, path, markdown in pages:
        full += [PAGE_MARKER.format(path=path, title=title), "", markdown.rstrip(), ""]
    llms_full_txt = "\n".join(full) + "\n"
    return llms_txt, llms_full_txt


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--root", type=Path, default=REPO_ROOT, help="Repository root. Default: the parent of scripts/.")
    parser.add_argument("--check", action="store_true", help="Write nothing. Exit with code 1 when a generated file is stale.")
    args = parser.parse_args(argv)
    outputs = dict(zip(("llms.txt", "llms-full.txt"), generate(args.root)))
    stale = []
    for name, content in outputs.items():
        target = args.root / "docs" / name
        current = target.read_text(encoding="utf-8") if target.is_file() else None
        if current == content:
            continue
        stale.append(name)
        if not args.check:
            target.write_text(content, encoding="utf-8")
            print(f"wrote {target.relative_to(args.root)} ({len(content)} characters)")
    if args.check and stale:
        print(f"stale: {', '.join(stale)}; run python3 scripts/gen_llms_txt.py", file=sys.stderr)
        return 1
    if not stale:
        print("llms.txt and llms-full.txt are up to date")
    return 0


if __name__ == "__main__":
    sys.exit(main())
