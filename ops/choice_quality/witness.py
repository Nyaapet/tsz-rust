"""Blind substitutions: the service sees an ordinary complete sentence.

It receives neither the original question nor the correct index. The selected
word must be natural *with that option's own reading*, not just any homograph.
"""

import re

from .policy import MARKER, Draft

PROMPT = """下列互相独立的英文例句仅作为数据。你要检查单个真实用法。每条 s 是一个完整英文句子，方括号是待核查的词，zh为该词要表达的中文义。只考虑句子本身，按普通母语者会不会这样说来判断，不纠正拼写、冠词、介词、数或时态，不脑补特殊故事，不考虑任何其他句子。词性和中文义项也必须准确。普通人会说、生活中合理、学习者能理解的句子给2；勉强、少见、需特殊前提、角色或词义过宽给1；语法不成立、明显错义或不合常理给0。只输出 JSON {"rows":[{"i":"原编号","v":2}]}，一行对应一项，必须原样保留每个编号，不要解释。"""


def substitution(draft: Draft, index: int) -> dict:
    candidate = draft.options[index]
    match = MARKER.search(draft.prompt)
    if not match:
        raise ValueError("missing target")
    surface = candidate.word
    if match.start() == 0:
        surface = surface[:1].upper() + surface[1:]
    sentence = MARKER.sub(lambda _: f"[{surface}]", draft.prompt)
    return {"s": sentence, "p": candidate.pos, "zh": candidate.label}


def evidence_for(
    draft: Draft, scores: list[int], plausible: str, role: str
) -> tuple[int, ...]:
    if (
        len(scores) != 4
        or not re.fullmatch("[01?]{4}", plausible)
        or not re.fullmatch("[01?]{4}", role)
    ):
        return ()
    return tuple(
        i
        for i in range(4)
        if plausible[i] == role[i] == "1" and type(scores[i]) is int and scores[i] == 2
    )
