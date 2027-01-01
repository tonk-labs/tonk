#!/usr/bin/env python3
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import release_builds as builds

W = builds.WORKFLOWS
PUSH = "github.event_name == 'push' && "


class ReleaseBuildTests(unittest.TestCase):
    def setUp(self):
        self.files = builds.repository()

    def change(self, path, old, new, count=1):
        text = self.files[path]
        self.assertIn(old, text, f"{path} no longer says it, so this test tests nothing")
        self.files[path] = text.replace(old, new, count)

    def refused(self, said):
        self.assertIn(said, "\n".join(builds.check(self.files)))

    def test_only_what_publishes_a_release_builds_one(self):
        self.assertEqual(builds.check(self.files), [])

    def test_another_workflow_that_says_release(self):
        for line in (
            "        run: nix build .#tonk-cli-release",
            "      TONK_BUILD: release",
            '        run: echo "TONK_BUILD=release" >> "$GITHUB_ENV"',
            f"      TONK_BUILD: ${{{{ {PUSH}'release' || 'trial' }}}}",
        ):
            with self.subTest(line):
                self.files[W + "cli-pin.yml"] = f"on:\n  workflow_dispatch:\n{line}\n"
                self.refused("cli-pin.yml:3: says which build it is")

    def test_a_script_that_says_release(self):
        self.files["scripts/deploy.sh"] = "TONK_BUILD=release cargo build\n"
        self.refused("scripts/deploy.sh:1:")

    def test_a_preview_that_is_a_release(self):
        choice = f"TONK_BUILD: ${{{{ {PUSH}'release' || 'trial' }}}}"
        for other in (
            "TONK_BUILD: release",
            "TONK_BUILD: ${{ github.event_name == 'pull_request' && 'release' || 'trial' }}",
            f"TONK_BUILD: ${{{{ {PUSH}'release' || 'release' }}}}",
            "TONK_BUILD: ${{ github.event_name != 'schedule' && 'release' || 'trial' }}",
        ):
            with self.subTest(other):
                self.setUp()
                self.change(W + "publish.yml", choice, other)
                self.refused("publish.yml:")

    def test_a_condition_that_belongs_to_another_workflow(self):
        self.change(W + "agent-peer.yml", "github.event_name == 'push' &&", "inputs.version != '' &&")
        self.refused("agent-peer.yml:")

    def test_a_pull_request_that_starts_a_release(self):
        self.change(W + "cli-dev.yml", "on:\n", "on:\n  pull_request:\n")
        self.refused("cli-dev.yml: builds a release for a pull request")

    def test_a_push_of_another_branch(self):
        self.change(W + "publish.yml", "branches: [main]", "branches: [main, next]")
        self.refused("publish.yml: builds a release for a push of something else")
        self.setUp()
        self.change(W + "release.yml", "    tags:\n      - 'v*'\n", "    paths:\n      - rust\n")
        self.refused("release.yml: builds a release for a push of any branch")

    def test_a_publisher_that_builds_a_trial(self):
        self.change(W + "release.yml", ".#tonk-cli-release", ".#tonk-cli")
        self.refused("release.yml: publishes a release and does not say tonk-cli-release")
        self.refused(": publishes a trial")

    def test_a_job_that_does_not_say(self):
        self.change(W + "publish.yml", "      TONK_BUILD: ", "      OTHER: ")
        self.refused("compiles tonk and does not say which build it is")

    def test_wrangler_rebuilding_the_other_one(self):
        self.change("wrangler.toml", ".#tonk-cloudflare-release-artifacts", ".#tonk-cloudflare-artifacts")
        self.refused("production is deployed as a trial")
        self.setUp()
        self.change("wrangler.toml", ".#tonk-cloudflare-preview-artifacts", ".#tonk-cloudflare-release-artifacts")
        self.refused("preview is deployed as a release")


if __name__ == "__main__":
    unittest.main()
