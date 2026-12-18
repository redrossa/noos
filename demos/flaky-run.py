"""Show the Flaky workflow's run of a commit, from GitHub's public API, for a demo.

    python3 demos/flaky-run.py <full commit hash> <runs>

Finds the run named `flaky <hash> x<runs>`, waits for it to complete if it is still going, and
prints its link and each `flaky (<platform>)` job with its conclusion. A job succeeds only
when no test failed in any of its runs, as .github/workflows/flaky.yml says; which tests failed
in a job that failed is in that job's summary, which GitHub shows only to a signed-in user.
Prints `no Flaky run of <hash> x<runs>` and exits 1 when there is none. Needs no GitHub login.
"""

import json
import sys
import time
import urllib.request

API = "https://api.github.com/repos/redrossa/noos/actions"


def get(path):
    request = urllib.request.Request(
        API + path, headers={"Accept": "application/vnd.github+json"}
    )
    with urllib.request.urlopen(request, timeout=30) as answer:
        return json.load(answer)


def find(sha, runs):
    title = f"flaky {sha} x{runs}"
    listed = get("/workflows/flaky.yml/runs?event=workflow_dispatch&per_page=100")
    for run in listed["workflow_runs"]:
        if run["display_title"] == title:
            return run
    return None


def main():
    sha, runs = sys.argv[1], sys.argv[2]
    run = find(sha, runs)
    if run is None:
        print(f"no Flaky run of {sha} x{runs}")
        return 1
    while run["status"] != "completed":
        time.sleep(60)
        run = get(f"/runs/{run['id']}")

    print(f"{run['display_title']}: {run['conclusion']}")
    print(run["html_url"])
    jobs = get(f"/runs/{run['id']}/jobs?per_page=100")["jobs"]
    for job in sorted(jobs, key=lambda job: job["name"]):
        if not job["name"].startswith("flaky ("):
            continue
        if job["conclusion"] == "success":
            print(f"  {job['name']}: success, no test failed in any of the {runs} runs")
        else:
            print(f"  {job['name']}: {job['conclusion']}, the tests that failed are in")
            print(f"    {job['html_url']}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
