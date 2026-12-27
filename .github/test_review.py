"""Offline tests. No credentials or network access required."""

import os
import unittest
from unittest.mock import patch

import review


class ReviewTests(unittest.TestCase):
    def setUp(self):
        self.pr = {
            "state": "open", "draft": False, "changed_files": 3,
            "user": {"type": "User", "login": "author"},
            "head": {"sha": "abc", "repo": {"full_name": "example/devq"}},
            "base": {"sha": "def", "ref": "main"},
        }
        self.enterContext(patch.dict(os.environ, GITHUB_REPOSITORY="example/devq",
                                     PR_NUMBER="42", EXPECTED_HEAD="abc",
                                     OPENAI_API_KEY="fixture", GH_TOKEN="fixture"))
        self.request = self.enterContext(patch.object(review, "request"))
        self.files = [
            {"filename": "huge", "patch": "x" * review.MAX_BYTES},
            {"filename": "image"},
            {"filename": "small", "patch": "@@ -1 +1 @@\n-a\n+b"},
        ]
        self.response = {
            "status": "completed", "usage": {"input_tokens": 3, "output_tokens": 5},
            "output": [{"type": "message", "content": [
                {"type": "output_text", "text": "Finding\n@mention"},
            ]}],
        }

    def test_eligibility(self):
        for changes in ({"draft": True}, {"head": {"sha": "abc", "repo": None}},
                        {"head": {"sha": "abc", "repo": {"full_name": "fork/devq"}}},
                        {"head": {"sha": "stale"}}, {"user": {"type": "Bot"}}):
            self.request.reset_mock()
            self.request.return_value = self.pr | changes
            review.main()
            self.assertEqual(self.request.call_count, 1)
        self.request.side_effect = [self.pr, {"permission": "read"}]
        review.main()

    def test_only_bounded_patches_and_advisory_comment(self):
        self.request.side_effect = [self.pr, {"permission": "write"}, self.files,
                                    self.pr, self.response, self.pr, {}]
        review.main()
        api = self.request.call_args_list[4].args
        self.assertEqual(api[0], "https://api.openai.com/v1/responses")
        self.assertIn("small", api[2]["input"])
        self.assertNotIn("huge", api[2]["input"])
        self.assertFalse(api[2]["store"])
        url, _, post = self.request.call_args.args
        self.assertTrue(url.endswith("/pulls/42/reviews"))
        self.assertEqual((post["event"], post["commit_id"]), ("COMMENT", "abc"))
        self.assertIn("1/3", post["body"])
        self.assertIn("\n    @mention", post["body"])

    def test_stale_result_is_discarded(self):
        self.request.side_effect = [self.pr, {"permission": "admin"}, self.files,
                                    self.pr, self.response, self.pr | {"head": {"sha": "new"}}]
        review.main()

    def test_no_false_success_on_incomplete_output(self):
        self.request.side_effect = [self.pr, {"permission": "write"}, self.files,
                                    self.pr, {"status": "incomplete"}]
        with self.assertRaisesRegex(SystemExit, "Incomplete"):
            review.main()


if __name__ == "__main__":
    unittest.main()
