"""Writes THIRD-PARTY-LICENSES.txt: the license texts of every crate that ends
up in a released binary, plus the Rust standard library and musl."""
import json
import pathlib
import subprocess

TARGETS = [
    "x86_64-pc-windows-msvc",
    "x86_64-unknown-linux-musl",
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
]
ROOT = pathlib.Path(__file__).resolve().parent.parent


def run(*args):
    return subprocess.run(args, cwd=ROOT, check=True, capture_output=True, text=True, encoding="utf-8").stdout


linked = set()
for target in TARGETS:
    tree = run("cargo", "tree", "--locked", "--target", target, "-e", "normal,no-proc-macro", "--prefix", "none", "--format", "{p}")
    for line in tree.splitlines():
        name, version = line.split()[:2]
        linked.add((name, version.lstrip("v")))

packages = {(p["name"], p["version"]): p for p in json.loads(run("cargo", "metadata", "--locked", "--format-version", "1"))["packages"]}
out = ["Open-source code contained in the released binaries.\n"]
for key in sorted(linked):
    package = packages[key]
    if package["name"] == "t3-thread-keeper":
        continue
    folder = pathlib.Path(package["manifest_path"]).parent
    files = sorted(f for f in folder.iterdir() if f.is_file() and f.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "COPYRIGHT", "NOTICE", "UNLICENSE")))
    out.append(f"{'=' * 78}\n{key[0]} {key[1]} ({package['license']})\n{package.get('repository') or ''}\n{'=' * 78}\n")
    if not files:
        out.append(f"No license file in the package. Authors: {', '.join(package['authors']) or 'not given'}.\n")
    for f in files:
        out.append(f"--- {f.name}\n{f.read_text(encoding='utf-8', errors='replace').strip()}\n")

out.append(f"{'=' * 78}\nSQLite (public domain), bundled by libsqlite3-sys\nhttps://sqlite.org/copyright.html\n{'=' * 78}\n")
out.append(f"{'=' * 78}\nRust standard library (MIT OR Apache-2.0)\nhttps://github.com/rust-lang/rust\n{'=' * 78}\nCopyright (c) The Rust Project Contributors\n")
out.append(f"""{'=' * 78}\nmusl libc (MIT), in the Linux binary\nhttps://musl.libc.org\n{'=' * 78}
Copyright (c) 2005-2020 Rich Felker, et al.

Permission is hereby granted, free of charge, to any person obtaining
a copy of this software and associated documentation files (the
"Software"), to deal in the Software without restriction, including
without limitation the rights to use, copy, modify, merge, publish,
distribute, sublicense, and/or sell copies of the Software, and to
permit persons to whom the Software is furnished to do so, subject to
the following conditions:

The above copyright notice and this permission notice shall be
included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.
IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT,
TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE
SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
""")
text = "\n".join(out).replace("\r\n", "\n")
(ROOT / "THIRD-PARTY-LICENSES.txt").write_bytes(text.encode("utf-8"))
print(f"{len(linked) - 1} crates, {len(text) // 1024} KB")
