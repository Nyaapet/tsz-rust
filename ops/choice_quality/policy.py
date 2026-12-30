"""Pure, version-bound policy for four-way English recognition practice.

Upstream resolves permissions, live publications, forms and sense bindings.
All option evidence is positional in this *editorial* order. Shuffle only after
admission. A missing verdict never means 'incorrect'.
"""

from __future__ import annotations

import hashlib
import json
import re
import unicodedata
from collections.abc import Iterable, Mapping
from dataclasses import asdict, dataclass
from itertools import combinations

LEVELS = ("Pre-A1", "A1", "A2", "B1", "B2", "C1", "C2")
POLICY = "recognition-contrast-v1"
MARKER = re.compile(r"\[([^\[\]]+)\]")


def normalize(value: str) -> str:
    return " ".join(unicodedata.normalize("NFKC", value).casefold().split())


def mask(prompt: str) -> str:
    text, n = MARKER.subn("____", prompt)
    match = MARKER.search(prompt)
    if n != 1 or not match or not match[1].strip() or "[" in text or "]" in text:
        raise ValueError("expected exactly one marked word")
    return text


def terms(text: str) -> set[str]:
    parts = re.split(r"[，、；。;,/|]", normalize(text))
    return {value for t in parts if (value := t.strip().removesuffix("的"))}


@dataclass(frozen=True)
class Candidate:
    entry: str
    publication: str
    meaning: str
    definition: str
    word: str
    label: str
    pos: str
    level: str
    region: str
    aliases: tuple[str, ...] = ()
    blocked_words: tuple[str, ...] = ()
    context_only: bool = False

    def available(self, level: str, region: str) -> bool:
        return (
            all(
                s.strip()
                for s in (
                    self.entry,
                    self.publication,
                    self.meaning,
                    self.definition,
                    self.word,
                    self.pos,
                )
            )
            and level in LEVELS
            and self.level in LEVELS
            and LEVELS.index(self.level) <= LEVELS.index(level)
            and self.region == region
            and region in ("AmE", "BrE")
            and bool(re.search(r"[\u3400-\u9fff]", self.label))
            and len(self.label.strip()) <= 14
            and 0 < len(terms(self.label)) <= 2
            and not re.search(r"[A-Za-z0-9（）()【】。]", self.label)
        )


@dataclass(frozen=True)
class Draft:
    prompt: str
    options: tuple[Candidate, ...]
    key: int
    level: str
    region: str

    def fingerprint(self) -> str:
        # Includes text, source versions, semantic blocks, order and key.
        blob = json.dumps(
            [POLICY, asdict(self)],
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        )
        return hashlib.sha256(blob.encode()).hexdigest()

    def scope(self) -> tuple[str, ...]:
        target = self.options[self.key]
        return (target.entry, target.meaning, self.level, self.region)


@dataclass(frozen=True)
class Evidence:
    fingerprint: str
    accepted: tuple[bool | None, ...]  # possible translations of the actual word
    fits: tuple[bool | None, ...]  # possible with the target physically removed
    role: tuple[bool | None, ...]  # fits the same role / contrast dimension
    usage: bool  # form, POS, meaning, naturalness, grade and locale
    distinct: bool  # all six pairs, including wrong vs wrong


def confusable(a: Candidate, b: Candidate) -> bool:
    if a.entry == b.entry or normalize(a.word) == normalize(b.word):
        return True
    if normalize(a.word) in map(normalize, b.blocked_words) or normalize(b.word) in map(
        normalize, a.blocked_words
    ):
        return True
    x, y = terms(a.label), terms(b.label)
    if (
        x & y
        or any(x & terms(v) for v in b.aliases)
        or any(y & terms(v) for v in a.aliases)
    ):
        return True
    # Conservatively reject a shorter reading inside another, even a single
    # character (e.g. 课 / 研讨课). This is a veto, never a synonym proof.
    return any(s in t or t in s for s in x for t in y)


def filter_pool(item: Draft, rows: Iterable[Candidate]) -> list[Candidate]:
    correct = item.options[item.key]
    context = set(re.findall(r"[a-z]+", normalize(mask(item.prompt))))
    result = []
    seen = set()
    for row in rows:
        if (
            not row.available(item.level, item.region)
            or row.context_only
            or row.pos != correct.pos
            or normalize(row.word) in context
            or confusable(correct, row)
        ):
            continue
        identity = (row.entry, row.publication, row.meaning, row.definition)
        if identity not in seen:
            result.append(row)
            seen.add(identity)
    return result


def issues(item: Draft) -> tuple[str, ...]:
    if len(item.options) != 4 or type(item.key) is not int or item.key not in range(4):
        return ("structure",)
    answer = item.options[item.key]
    try:
        rest = mask(item.prompt)
    except ValueError:
        return ("prompt",)
    mark = MARKER.search(item.prompt)
    if (
        not mark
        or normalize(mark[1]) != normalize(answer.word)
        or not re.search("[a-zA-Z]", rest)
        or re.search(
            r"(?<!\w)" + re.escape(normalize(answer.word)) + r"(?!\w)", normalize(rest)
        )
    ):
        return ("prompt",)
    wrong = [x for i, x in enumerate(item.options) if i != item.key]
    reasons = []
    if (
        not answer.available(item.level, item.region)
        or len(filter_pool(item, wrong)) != 3
    ):
        reasons.append("scope")
    if any(confusable(a, b) for a, b in combinations(item.options, 2)):
        reasons.append("overlap")
    lengths = [len("".join(terms(x.label))) for x in item.options]
    if max(lengths) > max(5, min(lengths) * 2.35) or max(lengths) - min(lengths) > 5:
        reasons.append("format")
    return tuple(reasons)


def assess(item: Draft, verdict: Evidence | None) -> tuple[str, ...]:
    reasons = list(issues(item))
    if verdict is None:
        return (*reasons, "missing_evidence")
    if verdict.fingerprint != item.fingerprint():
        return (*reasons, "stale")
    if verdict.usage is not True:
        reasons.append("usage")
    if verdict.distinct is not True and "overlap" not in reasons:
        reasons.append("overlap")
    if len(verdict.accepted) != 4 or any(
        x is not (n == item.key) for n, x in enumerate(verdict.accepted)
    ):
        reasons.append("answer_set")
    ready = {
        i
        for i, (fits, role) in enumerate(zip(verdict.fits, verdict.role))
        if fits is True and role is True
    }
    if (
        len(verdict.fits) != 4
        or len(verdict.role) != 4
        or item.key not in ready
        or len(ready) < 3
    ):
        reasons.append("weak")
    return tuple(reasons)


def choose(
    prior: Draft, alternatives: Iterable[Draft], evidence: Mapping[str, Evidence]
) -> Draft | None:
    """Retain an approved version exactly. Replacing a choice never deletes it."""
    if not assess(prior, evidence.get(prior.fingerprint())):
        return prior
    if (
        len(prior.options) != 4
        or type(prior.key) is not int
        or prior.key not in range(4)
    ):
        return None
    for alternative in alternatives:
        if (
            not assess(alternative, evidence.get(alternative.fingerprint()))
            and alternative.scope() == prior.scope()
        ):
            return alternative
    return None
