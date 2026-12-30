"""Reusable context slots for short elementary words; all labels are selectors.

A frame is *not* approval. Proposals still require grade, current-publication
identity, separate usage and substitution evidence, and all six exclusions.
"""

from __future__ import annotations

import hashlib
from collections.abc import Iterable, Mapping
from dataclasses import dataclass
from itertools import combinations
from pathlib import Path

from .pipeline import propose
from .policy import Candidate, Draft, filter_pool, normalize, terms


@dataclass(frozen=True)
class Frame:
    group: str
    pos: str
    template: str
    members: Mapping[str, str]

    def matches(self, row: Candidate) -> bool:
        gloss = self.members.get(normalize(row.word))
        return (
            row.pos == self.pos
            and bool(gloss)
            and bool(terms(gloss) & terms(row.label))
        )

    def text(self, word: str) -> str:
        if self.template.startswith("{word}"):
            word = word[:1].upper() + word[1:]
        return self.template.format(word=word)


def read_frames() -> list[Frame]:
    path = Path(__file__).with_name("frames.tsv")
    frames = []
    for no, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        if not line or line.startswith("#"):
            continue
        name, pos, template, tokens = line.split("\t")
        pairs = [s.split("=", 1) for s in tokens.split()]
        members = dict(pairs)
        if (
            len(members) < 4
            or len(members) != len(pairs)
            or template.count("{word}") != 1
            or not all(k and v and normalize(k) == k for k, v in members.items())
        ):
            raise ValueError(f"invalid frame at line {no}")
        frames.append(Frame(name, pos, template, members))
    return frames


def proposals(
    target: Candidate,
    pool: Iterable[Candidate],
    grade: str,
    frames: Iterable[Frame],
    limit: int,
) -> list[Draft]:
    if limit < 1:
        return []
    bank = list(pool)
    candidates = []
    for frame in frames:
        if not frame.matches(target):
            continue
        sentence = frame.text(target.word)
        shell = Draft(
            frame.text("[" + target.word + "]"), (target,), 0, grade, target.region
        )
        eligible = filter_pool(shell, (x for x in bank if frame.matches(x)))
        # Rank once per concept, independent of SQL order, then try triples.
        short = {}
        for peer in sorted(eligible, key=lambda x: (len(x.label), x.definition)):
            short.setdefault(peer.entry, peer)

        def rank(x):
            tie = hashlib.sha256((target.meaning + "|" + x.meaning).encode()).digest()
            return (abs(len(x.label) - len(target.label)), tie)

        peers = sorted(short.values(), key=rank)
        n = 0
        for triple in combinations(peers, 3):
            item = propose(target, triple, sentence, [1, 2, 3], grade)
            if item:
                spread = sum(abs(len(o.label) - len(target.label)) for o in triple)
                candidates.append((n, spread, item.fingerprint(), item))
                n += 1
                if n >= limit:
                    break
    return [r[-1] for r in sorted(candidates, key=lambda r: r[:3])[:limit]]
