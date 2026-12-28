"""Prebuild only. Read the choices of this branch from the Rust sources that own them."""
import json
import os
from pathlib import Path
import re
import sys


def string(value):
    if not value or not value.isprintable():
        raise ValueError("invalid model identifier or label")
    return json.dumps(value, ensure_ascii=False)


def one(pattern, text):
    found = re.findall(pattern, text, re.S)
    if len(found) != 1:
        raise ValueError(f"expected one match of {pattern}")
    return found[0]


# TUNA의 비연속 모델 번호를 보존한다.
server, picks, library = [Path(p).read_text(encoding="utf-8") for p in sys.argv[1:]]

table = one(r"const INTERNAL_MODELS: \[\(usize, &str, &str, &str\); \d+\] = \[(.*?)\];", server)
table = table.replace("SCARAB_ROOT", '"' + one(r'const SCARAB_ROOT: &str = "([^"]+)";', server) + '"')
entries = re.findall(r'\((\d+), "([^"]+)", "([^"]+)", "([^"]+)"\)', table)
indices = [int(row[0]) for row in entries]
internal = [row[1:] for row in entries]
if (len(entries) != int(one(r"const INTERNAL_MODELS: \[\(usize, &str, &str, &str\); (\d+)\]", server))
        or not entries or entries[0][:2] != ("0", "cd210")
        or len(set(indices)) != len(indices) or len({v[0] for v in internal}) != len(entries)
        or 5 in indices or not any(row[:2] == ("6","scarab") for row in entries)):
    raise ValueError("unverified TUNA internal ID table")
jetson = [("n16", "N16 Nav"), ("n16-kr-v8", "N16 KR v8")] + [(one(rf'pub const {k}: &str = "([^"]+)";', picks), k) for k in ("T6W5_ID", "SPRINGBOK_ID", "PARALLAX_ID", "LS2_ID")]

default = one(r'pub const DEFAULT: &str = "([^"]+)";', library)

(Path(os.environ["OUT_DIR"]) / "model_choices.rs").write_text(
    f"const INTERNAL_IDS: &[usize] = &{indices};\n"
    "const INTERNAL: &[(&str, &str, &str)] = &["
    + ", ".join(f"({string(a)}, {string(b)}, {string(c)})" for a, b, c in internal) + "];\n"
    "const JETSON: &[(&str, &str)] = &["
    + ", ".join(f"({string(a)}, {string(b)})" for a, b in jetson) + "];\n"
    f"const DEFAULT_EXTERNAL: &str = {string(default)};\n",
    encoding="utf-8",
)
