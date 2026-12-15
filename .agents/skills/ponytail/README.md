# Ponytail vendoring

This repository vendors all seven skills from
[DietrichGebert/ponytail v5.4.0](https://github.com/DietrichGebert/ponytail/tree/v5.4.0/skills)
under `.agents/skills/`. Each skill has its own directory.

- Upstream commit: `4b36f09c2754e7663f93afe1ee8b79b684e59356`
- Upstream release at that commit: v5.4.0
- Skills: `ponytail`, `ponytail-audit`, `ponytail-debt`, `ponytail-gain`,
  `ponytail-help`, `ponytail-review` and `ponytail-task-to-pr`
- Licence: [MIT](LICENSE)

Update all `skills/ponytail*/SKILL.md` files together from the same upstream
commit. Keep their contents and directory names unchanged. Put repository
rules in the root [AGENTS.md](../../../AGENTS.md#ponytail).

Default repository use is Ponytail **full** mode. Do not use **ultra** unless
the operator explicitly requests it.
