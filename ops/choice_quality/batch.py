"""Offline, read-only admission of previously reviewed recognition choices.

Input scope and audit receipts must come from a trusted, authorized exporter;
never accept them from a learner or a model. Output contains references only.
"""

from __future__ import annotations

import argparse
import json
import sys
from collections.abc import Mapping
from pathlib import Path

from .policy import Candidate, Draft
from .release import Audit, Pair, result, select_pair


def _draft(body) -> Draft:
    if not isinstance(body, dict) or set(body) != {
        "prompt",
        "region",
        "options",
        "key",
        "level",
    }:
        raise ValueError("invalid draft")
    if not isinstance(body["options"], (list, tuple)) or len(body["options"]) != 4:
        raise ValueError("four options required")
    if type(body["key"]) is not int or body["key"] not in range(4):
        raise ValueError("invalid answer")
    if not all(isinstance(body[k], str) for k in ("prompt", "region", "level")):
        raise ValueError("invalid prompt context")
    options = []
    for raw in body["options"]:
        if not isinstance(raw, dict):
            raise TypeError("invalid candidate")
        fields = dict(raw)
        for key in ("aliases", "blocked_words"):
            seq = fields.get(key, ())
            if not isinstance(seq, (list, tuple)) or any(
                not isinstance(v, str) for v in seq
            ):
                raise ValueError("invalid exclusion")
            fields[key] = tuple(seq)
        if type(fields.get("context_only", False)) is not bool or any(
            not isinstance(fields.get(k), str)
            for k in (
                "entry",
                "publication",
                "meaning",
                "definition",
                "word",
                "label",
                "pos",
                "level",
                "region",
            )
        ):
            raise ValueError("invalid candidate fields")
        options.append(Candidate(**fields))
    return Draft(
        body["prompt"], tuple(options), body["key"], body["level"], body["region"]
    )


def _pair(body) -> Pair:
    if not isinstance(body, (list, tuple)) or len(body) != 2:
        raise ValueError("two regional drafts required")
    return _draft(body[0]), _draft(body[1])


def evaluate(record: dict, current: Mapping[str, str]) -> dict:
    if not isinstance(record, dict) or set(record) != {
        "prior",
        "alternatives",
        "audits",
    }:
        raise ValueError("expected prior, alternatives and audits")
    prior = _pair(record["prior"]) if record["prior"] is not None else None
    others = [_pair(raw) for raw in record["alternatives"]]
    pairs = ([prior] if prior else []) + others
    if not pairs:
        raise ValueError("missing scope")
    requested = pairs[0][0].scope()
    if any(pair[0].scope() != requested for pair in pairs):
        raise ValueError("candidate outside requested scope")
    evidence = {}
    for raw in record["audits"]:
        audit = Audit(**raw)
        if audit.fingerprint in evidence:
            raise ValueError("duplicate review")
        evidence[audit.fingerprint] = audit
    selected = select_pair(prior, others, evidence, current)

    def keys(pair):
        return [d.fingerprint() for d in pair]

    diagnostics = [
        {
            "ids": keys(pair),
            "issues": [
                list(result(d, evidence.get(d.fingerprint()), current)) for d in pair
            ],
        }
        for pair in pairs
    ]
    return {
        "state": ("keep" if selected == prior else "candidate") if selected else "hold",
        "selected": keys(selected) if selected else [],
        "reviews": diagnostics,
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "current", type=Path, help="trusted eligible entry to publication map"
    )
    args = parser.parse_args()
    current = json.loads(args.current.read_text(encoding="utf-8"))
    if not isinstance(current, dict) or not all(
        isinstance(v, str) and v for v in current.values()
    ):
        parser.error("expected eligible entry to publication map")
    for line_no, line in enumerate(sys.stdin, 1):
        try:
            response = evaluate(json.loads(line), current)
        except (ValueError, TypeError, KeyError) as exc:
            raise SystemExit(f"invalid reviewed input at line {line_no}") from exc
        print(json.dumps(response, ensure_ascii=False))


if __name__ == "__main__":
    main()
