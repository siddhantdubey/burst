# Using Burst with coding agents

The binary includes the [Burst skill](../skills/burst/SKILL.md). It describes how to select tasks, bound parallelism, interpret results, resume work and check remote permissions. No credentials, agent hooks or background services are installed.

```sh
burst skill show
burst skill install codex
burst skill install claude
```

Install for the agent you use. The [Codex location](https://developers.openai.com/codex/skills/) is `~/.agents/skills/burst/SKILL.md`. The [Claude Code location](https://code.claude.com/docs/en/skills) is `~/.claude/skills/burst/SKILL.md`. Add `--project` to install below your current directory instead. Review changes before committing a project skill.

Use `burst skill install codex --check` to verify a copy. The installer leaves customizations alone. If a file differs, compare against `burst skill show` and merge changes as needed. To uninstall, remove just the installed file.

## Try it

Start an agent session with `burst` on PATH. Invoke `$burst` in Codex or `/burst` in Claude Code with a request like this one.

> Preview the independent tests in this project. Run them locally on up to four workers if the split covers the intended suite. Show me the run ID, failing files and the shortest useful error excerpts.

For longer runs, ask the agent to use `--detach`, then check `burst status ID --json` or wait for the exit with `burst wait ID`. Detached work runs on the machine where Burst was started. The agent host must allow background processes to survive command completion. Share the same `BURST_HOME` across sessions that should see each other's runs, reservations and pools.

A skill supplies instructions. It cannot grant filesystem, network or billing permissions. Review any destination and [budget](budget.md) before authorizing remote workloads.
