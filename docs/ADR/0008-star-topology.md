# 8. The host relays everything

**Decision.** Everybody connects to the host only.
**Why.** One place to approve people and enforce roles, one firewall rule, and one connection
per guest. Rooms hold at most 8 people.
**Cost.** If the host leaves, the room ends. A dishonest host could alter what it forwards;
people should only join hosts they trust.
