"""Extract reproducible text-model reference rates from a models.dev API snapshot."""

import argparse
import gzip
import hashlib
import json
from pathlib import Path

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("snapshot", type=Path)
parser.add_argument("--date", required=True)
parser.add_argument("--out", type=Path, required=True)
args = parser.parse_args()
source = args.snapshot.read_bytes()
if args.snapshot.suffix == ".gz":
    source = gzip.decompress(source)
catalog = json.loads(source)
rates = {}
for provider in ("anthropic", "google", "openai"):
    rates[provider] = {
        name: model["cost"]
        for name, model in sorted(catalog[provider]["models"].items())
        if "cost" in model
        and "text" in model.get("modalities", {}).get("output", [])
        and "input" in model["cost"]
        and "output" in model["cost"]
    }
result = {
    "date": args.date,
    "source": "https://models.dev/api.json",
    "sha256": hashlib.sha256(source).hexdigest(),
    "providers": rates,
}
args.out.write_text(json.dumps(result, indent=2, sort_keys=True) + "\n")
