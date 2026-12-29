# Instructions for coding assistants

Read `docs/PLAN.md` first. It says what is built, in which order, and what must
hold before a milestone counts as done. Keep it true: when something turns out
different, change the plan in the same commit and say why.

## Fixed: do not change these without asking

- From scratch: no Linux kernel, no Docker in the system. The kernel contains no
  outside code.
- Very light. fridolin comes installed as core or node and runs directly on the
  system. FrIDE comes installed too.
- It runs on the GMKtec EVO-X1 Pro **and** in a virtual machine. Development and
  tests happen in virtual machines. A change that breaks one of the two is not
  done.
- FrIDE's walls are its buckets. All workspaces of a bucket share one virtual
  machine; workspaces are not separated from each other.

## Rules

- **No code from [Capybara](https://github.com/adrianliechti/capybara)**: on
  28 December 2026 it had no licence. Ideas are fine. Do not copy, translate or
  closely paraphrase it. The same goes for Linux's source (GPL): work from
  documentation and from what programs do.
- **Never touch a fridolin that is in use** on the development computer: its
  containers, its volume, `~/.fridolin`, `~/.fridolin-secrets`, or its WhatsApp
  account. A test core here is always unpaired and has its own empty data folder.
- **No secrets** in this repository, in images, logs or chat. Tests use the fake
  AI server in `tests/claude-run`. Where a real login is needed, a person types
  it, never an assistant.
- **Nothing personal** in this repository, in commit messages or in logs: no names
  of people, no addresses, nothing about who uses what where. It is public.
- Milestone 0 is go or no-go. If it fails for a reason that cannot be fixed,
  stop and say so.
- The development computer may have a fridolin in use. Keep builds and virtual
  machines within half of its processors and memory, and keep build output out of
  git.
