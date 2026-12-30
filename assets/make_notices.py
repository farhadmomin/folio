"""Writes THIRD-PARTY.txt: the licenses of everything Folio is built from. Run it from the project folder."""
import collections, json, pathlib, re, subprocess

raw = subprocess.run(["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", "x86_64-pc-windows-gnu"], capture_output=True, check=True).stdout
meta = json.loads(raw)
used = {n["id"] for n in meta["resolve"]["nodes"]} - set(meta["workspace_members"])
texts, bare = collections.defaultdict(list), []
for p in sorted((p for p in meta["packages"] if p["id"] in used), key=lambda p: (p["name"], p["version"])):
    root = pathlib.Path(p["manifest_path"]).parent
    name = f'{p["name"]} {p["version"]}'
    found = [f for f in sorted(root.rglob("*")) if f.is_file() and re.match(r"(?i)(un)?(licen[cs]e|copying|notice|ofl|ufl)\b", re.sub(r"[-_.]", " ", f.name)) and f.suffix.lower() in ("", ".txt", ".md", ".mit", ".apache") or f.name.upper().startswith("LICENSE-")]
    for f in found:
        texts["\n".join(l.rstrip() for l in f.read_text("utf-8", "replace").strip().splitlines())].append(name)
    if not found:
        bare.append(f'{name}: {p["license"]}, {", ".join(p["authors"]) or p["repository"]}')
out = ["Folio is built from the packages below. Each is used under the license shown with it.\n"]
for text, names in sorted(texts.items(), key=lambda t: t[1]):
    out.append("=" * 80 + "\n" + ", ".join(dict.fromkeys(names)) + "\n" + "-" * 80 + "\n" + text + "\n")
if bare:
    out.append("=" * 80 + "\nThese packages name their license without including its text:\n\n" + "\n".join(bare) + "\n")
pathlib.Path("THIRD-PARTY.txt").write_text("\n".join(out), "utf-8", newline="\n")
print(len(used), "packages,", len(texts), "texts,", len(bare), "without a text")
