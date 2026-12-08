# Spec conventions

Acceptance criteria are exact specs: two implementers must build the same
observable behavior. These conventions apply to every feature, so an issue
only states what they don't settle. An issue's criteria override a convention
when they say otherwise.

## Output and exit codes

- Results go to stdout. A command with no result prints nothing.
- Errors go to stderr as one line, `noos: <message>`, or
  `noos-install: error: <message>` for the installers. The installers also
  print their progress on stderr, as `noos-install: <message>`. Nothing else is
  printed on stderr, including the output of commands run internally.
- Exit codes are 0 for success, 1 for failure, and 2 for a usage error. Usage
  errors are printed in the CLI's existing usage-error format.
- A new command's `--help` follows the existing commands' layout, and commands
  are listed in alphabetical order.

## Failures

- A command stops at its first failure and prints that failure's error.
- Steps that undo or restore after a failure still run. If one of them also
  fails, its error line follows the first error.
- A failure that "changes nothing" leaves nothing it created behind and
  nothing that existed modified.
- When a step fails after earlier steps changed something, its error says
  what was left and what to run to recover.

## Values from the system

- A value the system can't report is shown as `unknown`. That covers a source
  that is missing, fails, prints nothing, or prints something unparseable.
- A list the system can't report is empty. An item in a list whose shown
  values can't all be read is left out.
- Text from the system, such as names and paths, is shown decoded (escapes
  like `\040` become the characters they stand for), with leading and trailing
  whitespace removed.
- Where a criterion names a system file or tool, such as `df -B1`, it defines
  the value, not how noos must read it.

## Formatting

- Sizes use binary units: the largest of B, KiB, MiB, GiB and TiB in which the
  value is at least 1, with one decimal, halves rounded up. Bytes have no
  decimal.
- Lists are ordered by their shown text, comparing bytes, unless a criterion
  gives an order. Ties are broken by the next shown value. Lengths of text are
  counted in bytes.
- Paths are shown absolute, without `.` or `..` parts, and without a trailing
  separator except on a root such as `/` or `C:\`.

## Environment variables

- An empty environment variable behaves as if it were unset.
- An invalid value fails with `<NAME> is '<value>'; <what it takes>`.
- Variables starting with `NOOS_TEST_` exist only for tests. They are
  documented as such, and an issue may add them so its criteria can be tested.

## Platforms

- An issue specifies behavior on the platforms noos supports on `main` when it
  is written, and doesn't cover other platforms.
- An issue that adds a platform covers how the existing commands behave there.

## Nodes and timing

- Anything one node causes on another happens within 10 seconds of the
  command that causes it exiting, while both nodes run and can reach each
  other.
- A node keeps working with nodes on the previous release, named by its exact
  version such as `0.1.0`: `join`, `net` and `ping` between them behave as
  before.

## Security

Like every convention, an issue's criteria override these rules only where
they say so explicitly.

- A node accepts a connection from another node only when that node is a
  member of its network, except to join with an invite that is still valid.
- A feature that lets a member act on another node, such as running commands
  or reaching its sockets, is off on that node until its owner turns it on.
- Files and sockets noos creates that hold secrets, record what members did,
  or give control of the node can be read, written and connected to only by
  the user the node runs as.
- An address a feature serves on for clients on the same machine, such as a
  TCP address a local program connects to, is a loopback address:
  `127.0.0.1`, `[::1]` or `localhost`. The connections between nodes are not
  covered.
- Secrets, such as tokens and keys, never appear in output, errors or logs.
  An invite code is printed only by `noos invite`, which exists to print it.

## Anything else

- Anything an issue and these conventions leave open follows the closest
  existing noos behavior. Where none exists, the implementer chooses, states
  the choice in the pull request, and tests it.
