#!/usr/bin/env python3
"""Merges tools/i18n_ja.py (Japanese for every key, plus the newer keys of all languages) into assets/i18n.json."""
import json, os, sys
here = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, here)
from i18n_ja import JA, NEW
path = os.path.join(here, "..", "assets", "i18n.json")
j = json.load(open(path))
if not any(l[0] == "ja" for l in j["langs"]):
    j["langs"].append(["ja", "日本語"])
j["d"]["ja"] = dict(JA)
for lang, kv in NEW.items():
    j["d"].setdefault(lang, {}).update(kv)
# every language needs every English key (the program falls back to English, but it should not have to)
en = j["d"]["en"]
for lang, m in j["d"].items():
    miss = [k for k in en if k not in m]
    if miss:
        print("missing in", lang, miss)
open(path, "w").write(json.dumps(j, ensure_ascii=False, separators=(",", ":")))
print({l: len(m) for l, m in j["d"].items()})
