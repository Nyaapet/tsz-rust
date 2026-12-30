"""Reviewed *unsafe pairs*, not an equivalence relation or an answer source.

Nothing here licenses another question. A block survives a different option
order, wording separator, or a newly generated identifier.
"""

from __future__ import annotations

import re
from collections.abc import Sequence
from dataclasses import dataclass
from itertools import combinations
from pathlib import Path

from .policy import normalize, terms


@dataclass(frozen=True)
class Conflicts:
    families: tuple[frozenset[str], ...]

    @classmethod
    def defaults(cls):
        groups = (
            Path(__file__)
            .with_name("unsafe_groups.txt")
            .read_text(encoding="utf-8")
            .splitlines()
        )
        return cls(tuple(frozenset(s.split()) for s in groups))

    def check(
        self, word: str, pos: str, prompt: str, labels: Sequence[str]
    ) -> tuple[str, ...]:
        parts = [terms(z) for z in labels]
        reasons = []
        if any(
            any(group & a and group & b for group in self.families)
            for a, b in combinations(parts, 2)
        ):
            reasons.append("semantic_veto")
        context = normalize(prompt)
        if (
            normalize(word) == "speaker"
            and pos == "noun"
            and re.search(r"(?:\bfluent\s+\[speaker\]|\[speaker\]\s+of\b)", context)
            and any(z & {"演讲者", "发言者", "发言人", "扬声器"} for z in parts)
        ):
            reasons.append("usage")
        if (
            normalize(word) == "fighting"
            and pos == "adjective"
            and re.search(
                r"\bthe\s+\[fighting\]\s+(between|in|over|was|has|had|lasted)\b",
                context,
            )
        ):
            reasons.append("usage")
        if (
            pos == "noun"
            and normalize(word) == "family"
            and re.search(
                r"\bvisit(?:s|ed|ing)? (?:my|his|her|their|our|your) \[family\]",
                context,
            )
            and any("家庭" in z for z in parts)
        ):
            reasons.append("usage")
        if (
            pos == "noun"
            and normalize(word) == "yesterday"
            and re.search(
                r"(?:called|visited|arrived|left|came|met|went)(?: me| us| her| him)? \[yesterday\]",
                context,
            )
        ):
            reasons.append("usage")
        # Local, non-transitive exceptions. Never extrapolate across meanings.
        exclusions = {
            "pack": ({"包", "一包"}, {"一套", "一组", "一副"}),
            "silly": ({"愚蠢", "傻"}, {"不必要", "荒唐"}),
            "uncomfortable": ({"身体不舒服", "不舒服"}, {"紧张", "不自在"}),
        }
        if normalize(word) in exclusions:
            left, right = exclusions[normalize(word)]
            if any(
                x & left and y & right
                for i, x in enumerate(parts)
                for j, y in enumerate(parts)
                if i != j
            ):
                reasons.append("semantic_veto")
        return tuple(dict.fromkeys(reasons))
