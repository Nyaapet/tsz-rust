"""Pure adapters between untrusted proposal/review JSON and the policy.

All IDs in model output are scoped to an input list. No provider, DB or writes.
"""

from __future__ import annotations

import hashlib
import re
from collections.abc import Iterable, Mapping, Sequence

from .policy import Candidate, Draft, Evidence, assess, issues, mask


def propose(
    target: Candidate,
    pool: Sequence[Candidate],
    sentence: str,
    choices: list[int],
    level: str,
) -> Draft | None:
    """Resolve a one-based shortlist. Reject fabricated and ambiguous references."""
    if (
        not isinstance(choices, list)
        or len(choices) != 3
        or any(type(x) is not int or not 1 <= x <= len(pool) for x in choices)
        or len(set(choices)) != 3
    ):
        return None
    if (
        not isinstance(sentence, str)
        or not (3 <= len(sentence.split()) <= 16)
        or len(sentence) > 160
    ):
        return None
    if any(c in sentence for c in "[]<>_+"):
        return None
    pattern = r"(?<!\w)" + re.escape(target.word) + r"(?!\w)"
    prompt, n = re.subn(pattern, r"[\g<0>]", sentence.strip(), flags=re.IGNORECASE)
    if n != 1:
        return None
    candidates = [target, *(pool[x - 1] for x in choices)]
    # Do not teach the reviewers that the answer is always first.
    candidates.sort(
        key=lambda row: hashlib.sha256(
            f"{target.meaning}|{row.definition}|{sentence}".encode()
        ).digest()
    )
    result = Draft(
        prompt, tuple(candidates), candidates.index(target), level, target.region
    )
    return None if issues(result) else result


def identity(c: Candidate):
    return c.entry, c.publication, c.meaning, c.definition, c.label, c.pos, c.level


def pair_scope(a: Draft, b: Draft) -> bool:
    return (
        a.region == "AmE"
        and b.region == "BrE"
        and a.level == b.level
        and not issues(a)
        and not issues(b)
        and identity(a.options[a.key]) == identity(b.options[b.key])
        and {identity(c) for c in a.options} == {identity(c) for c in b.options}
    )


def request_id(kind: str, item: Draft) -> str:
    return hashlib.sha256((kind + ":" + item.fingerprint()).encode()).hexdigest()[:24]


def review_batch(kind: str, items: Iterable[Draft]) -> list[dict]:
    batch = {}
    for item in items:
        if issues(item):
            raise ValueError("review requested for an invalid draft")
        target = item.options[item.key]
        token = request_id(kind, item)
        data = {"i": token, "s": item.prompt, "p": target.pos}
        if kind == "mask":
            data.update(
                s=mask(item.prompt), choices=[[x.word, x.label] for x in item.options]
            )
        elif kind in {"sense", "bind"}:
            data.update(l=item.level, options=[x.label for x in item.options])
            if kind == "bind":
                data.update(answer=target.label, locale=item.region)
        else:
            raise ValueError("unknown review")
        batch[token] = data
    return list(batch.values())


def unique(rows: Iterable[dict]) -> dict[str, dict]:
    parsed = {}
    repeats = set()
    for row in rows:
        if not isinstance(row, dict) or not isinstance(row.get("i"), str):
            continue
        if row["i"] in parsed:
            repeats.add(row["i"])
        parsed[row["i"]] = row
    return {k: v for k, v in parsed.items() if k not in repeats}


def bits(s) -> tuple[bool | None, ...]:
    if not isinstance(s, str) or not re.fullmatch("[01?]{4}", s):
        return ()
    return tuple({"0": False, "1": True, "?": None}[c] for c in s)


def yes(value) -> bool:
    return type(value) is int and value == 1


def joins(
    items: Iterable[Draft],
    masked: Iterable[dict],
    semantic: Iterable[dict],
    usage: Iterable[dict],
) -> dict[str, Evidence]:
    sources = [
        (key, unique(values))
        for key, values in (("mask", masked), ("sense", semantic), ("bind", usage))
    ]
    result = {}
    for item in items:
        m, s, b = (data.get(request_id(k, item)) for k, data in sources)
        if m is None or s is None or b is None:
            continue
        token = item.fingerprint()
        result[token] = Evidence(
            token,
            bits(s.get("match")),
            bits(m.get("fits")),
            bits(m.get("role")),
            all(yes(v) for v in [s.get("natural"), b.get("usage"), b.get("fair")]),
            yes(s.get("distinct")),
        )
    return result


def score(item: Draft, ev: Evidence) -> tuple[int, int]:
    lengths = [len(x.label) for x in item.options]
    return sum(a is True and b is True for a, b in zip(ev.fits, ev.role)), min(
        lengths
    ) - max(lengths)


def best(items: Iterable[Draft], evidence: Mapping[str, Evidence]) -> Draft | None:
    """Prefer three credible alternatives, then similar label lengths."""
    valid = [x for x in items if not assess(x, evidence.get(x.fingerprint()))]
    return max(valid, key=lambda x: score(x, evidence[x.fingerprint()]), default=None)


def best_pair(pairs: Iterable[tuple[Draft, Draft]], evidence: Mapping[str, Evidence]):
    """A good review in one region must not hide a weak or missing second one."""
    allowed = [
        pair
        for pair in pairs
        if pair_scope(*pair)
        and all(not assess(x, evidence.get(x.fingerprint())) for x in pair)
    ]
    return max(
        allowed,
        key=lambda pair: min(score(x, evidence[x.fingerprint()]) for x in pair),
        default=None,
    )
