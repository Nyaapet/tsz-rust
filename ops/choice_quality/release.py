"""Final offline admission. Resolve both variants against trusted current sources.

The caller, not model text, resolves each reviewed selection to the indicated
index and binds the audit to this exact draft at submission time. The current
publication map is restricted to eligible sources in the user's allowed scope.
"""

from __future__ import annotations

from collections.abc import Iterable, Mapping
from dataclasses import dataclass

from .pipeline import pair_scope
from .policy import Draft, issues
from .redflags import Conflicts

Pair = tuple[Draft, Draft]
BLOCKS = Conflicts.defaults()


@dataclass(frozen=True)
class Audit:
    fingerprint: str
    solves: tuple[int, int]
    match: bool
    fair: bool
    third: tuple[int, ...]  # all acceptable answers, not merely best one
    substitutions: tuple[int, ...]  # outside a quiz: 2 natural, 1 borderline, 0 invalid


def result(
    draft: Draft, audit: Audit | None, current: Mapping[str, str]
) -> tuple[str, ...]:
    """Fail closed. Never reinterpret an out-of-date or partial review."""
    blocked = list(issues(draft))
    if blocked:
        return tuple(blocked)
    if any(current.get(x.entry) != x.publication for x in draft.options):
        blocked.append("source_changed")
    target = draft.options[draft.key]
    blocked.extend(
        BLOCKS.check(
            target.word, target.pos, draft.prompt, [o.label for o in draft.options]
        )
    )
    if audit is None:
        return (*blocked, "missing_evidence")
    if audit.fingerprint != draft.fingerprint():
        return (*blocked, "stale")
    if (
        len(audit.solves) != 2
        or len(audit.third) != 1
        or any(
            type(key) is not int or key != draft.key
            for key in (*audit.solves, *audit.third)
        )
    ):
        blocked.append("answer_set")
    if audit.match is not True:
        blocked.append("usage")
    if audit.fair is not True:
        blocked.append("quality")
    values = audit.substitutions
    # Target fidelity is assessed with source context by the two usage audits.
    # Only the three alternative witnesses count toward distractor strength.
    if (
        len(values) != 4
        or any(type(v) is not int or v not in (0, 1, 2) for v in values)
        or sum(v == 2 and j != draft.key for j, v in enumerate(values)) < 2
    ):
        blocked.append("weak")
    return tuple(blocked)


def select_pair(
    prior: Pair | None,
    alternatives: Iterable[Pair],
    reviews: Mapping[str, Audit],
    current: Mapping[str, str],
) -> Pair | None:
    """Never overwrite a prior. Require the same meaning, level and live sources."""
    wanted = None
    if prior is not None:
        if not pair_scope(*prior):
            return None
        wanted = prior[0].scope()
        if all(not result(d, reviews.get(d.fingerprint()), current) for d in prior):
            return prior
    for pair in alternatives:
        if not pair_scope(*pair):
            continue
        if wanted is None:
            wanted = pair[0].scope()
        if wanted != pair[0].scope():
            continue
        if all(not result(d, reviews.get(d.fingerprint()), current) for d in pair):
            return pair
    return None
