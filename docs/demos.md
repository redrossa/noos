# Demos

Every PR shows its change working in a terminal recording, made with
[VHS](https://github.com/charmbracelet/vhs) from a tape committed with the PR.
Anyone can re-record it from the tape. VHS needs ttyd, which mise installs on
Linux and Windows; on macOS, install it with `brew install ttyd`.

1. Write `demos/<name>.tape`, which runs the change's happy path. For a bug,
   it runs the issue's steps to reproduce, now giving the expected behavior.
   Start from `demos/net.tape`, which shows how to run nodes on a local-only
   network and clean up after them.

2. Build noos, then record the tape from the repo root. It writes
   `demos/<name>.gif`, which git ignores.

   ```sh
   cargo build -p noos-cli
   mise x -- vhs demos/<name>.tape
   ```

3. Publish the GIF on the `demos` branch, at `pr-<number>/<name>.gif`. That
   branch holds only demo media, shares no history with `main`, and is never
   merged. The GIF goes to GitHub's API as JSON on stdin, because it is too
   big for a command-line argument.

   ```sh
   printf '{"branch":"demos","message":"%s","content":"%s"}' \
     "chore: add the <name> demo of #<number>" \
     "$(base64 < demos/<name>.gif | tr -d '\n')" |
     gh api -X PUT repos/redrossa/noos/contents/pr-<number>/<name>.gif --input -
   ```

   To replace a published GIF, add its current `sha` to the JSON, as
   `"sha":"<sha>"`. This prints it:

   ```sh
   gh api -q .sha \
     "repos/redrossa/noos/contents/pr-<number>/<name>.gif?ref=demos"
   ```

4. Embed it in the PR's Demo section:

   ```markdown
   ![<name>](https://raw.githubusercontent.com/redrossa/noos/demos/pr-<number>/<name>.gif)
   ```
