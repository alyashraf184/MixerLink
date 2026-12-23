# 4. Last writer wins, per control

**Decision.** Every control is its own register. The edit with the highest hybrid logical
clock wins; ties are broken by peer id.
**Why.** All computers reach the same result in whatever order edits arrive, and "the last
person to touch the fader wins" is what people expect. PC clocks differ, so a hybrid clock
(time plus counter) keeps cause before effect.
**Cost.** Two people on one fader at the same moment: one of them loses.
