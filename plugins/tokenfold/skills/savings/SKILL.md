---
name: savings
description: Show the retained Tokenfold proxy token savings summary.
disable-model-invocation: true
---

Run only `tokenfold stats --statusline` using the installed Tokenfold CLI.
Do not pass arguments from the prompt. Return the single summary line.
A tilde means estimated counts. This is retained local proxy activity,
not a live session or a billing total.

If the command fails, report that the summary is unavailable. Do not
read ledger files, expose diagnostics, install software, change settings,
enable analytics, start a service, or contact a provider.
