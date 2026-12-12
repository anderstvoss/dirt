# Structured digest vectors

Each accepted canonical encoding vector in the parent directory has a digest
file with the same stem here. The bundle bytes use a hex fixture so they can
retain the framing LF after the last section. Each digest line is
`KIND ALGORITHM:HEX` and ends in LF.

Run this independent check from the parent vectors directory. It computes
every recorded digest with Python's standard library and projects manifest
entries with only their content fields.

```python
import hashlib
from pathlib import Path


def digest(domain, body):
    prefix = b"dirt/" + domain.encode("ascii") + b"/v1\n"
    return "sha256:" + hashlib.sha256(prefix + body).hexdigest()


def section_rows(kind, sections):
    rows = {
        "section-" + name: digest("section/" + name, body)
        for name, body in sorted(sections.items())
    }
    identity = "".join(f"{name} {rows['section-' + name]}\n" for name in sorted(sections))
    rows["part-" + kind] = digest("part/" + kind, identity.encode("ascii"))
    return rows


def bundle_sections(data):
    header, _, remaining = data.partition(b"\n")
    assert header == b"dirt-bundle 1"
    sections = {}
    while remaining:
        frame, _, remaining = remaining.partition(b"\n")
        marker, name, length = frame.split(b" ")
        assert marker == b"section"
        size = int(length)
        body, separator, remaining = remaining[:size], remaining[size:size + 1], remaining[size + 1:]
        assert separator == b"\n"
        sections[name.decode("ascii")] = body
    return sections


count = 0
for expected in sorted(Path("digests").glob("*.txt")):
    source = Path(expected.name)
    if not source.exists():
        body = bytes.fromhex(source.with_suffix(".hex").read_text())
        actual = section_rows("filesystem", bundle_sections(body))
    else:
        body = source.read_bytes()
        if body.startswith(b"dirt-manifest 1\n"):
            header, *entries, empty = body.split(b"\n")
            assert not empty
            widths = {b"d": 2, b"l": 3, b"f": 4, b"p": 2, b"c": 3, b"b": 3}
            projected = [header]
            for entry in entries:
                fields = entry.split(b" ")
                projected.append(b" ".join(fields[:widths[fields[1]]]))
            actual = {
                "content-tree": digest("content-tree", b"\n".join(projected) + b"\n"),
                "full-state": digest("full-state", body),
            }
        elif body.startswith(b"dirt-record 1\n"):
            actual = {"record": digest("record", body)}
        elif body.startswith(b"dirt-observations 1\n"):
            actual = {"section-observations": digest("section/observations", body)}
        else:
            assert body.startswith(b"dirt-provenance 1\n")
            actual = section_rows("capture", {"provenance": body})
    written = "".join(f"{kind} {value}\n" for kind, value in actual.items())
    assert written == expected.read_text(), expected
    count += len(actual)
print(f"verified {count} digests")
```
