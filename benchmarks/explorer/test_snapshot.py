import unittest

from snapshot import activity


class PrivacyTests(unittest.TestCase):
    def test_extracts_only_structured_activity(self):
        secret = "do-not-record-this"
        step = {
            "step_id": 4,
            "source": "agent",
            "message": secret,
            "tool_calls": [
                {
                    "tool_call_id": "a",
                    "function_name": "run_shell",
                    "arguments": {"command": "python -m pytest " + secret},
                },
                {
                    "tool_call_id": "b",
                    "function_name": "write_file",
                    "arguments": {"path": "/Users/private/secret", "content": secret},
                },
            ],
            "observation": {
                "results": [
                    {"source_call_id": "b", "content": "tool error: " + secret},
                    {"source_call_id": "a", "content": "exit_code: 0\\n" + secret},
                ]
            },
        }
        rows = activity([step])
        self.assertNotIn(secret, str(rows))
        self.assertNotIn("/Users", str(rows))
        self.assertEqual(rows[0][2:4], ["pytest", "Exit 0"])
        self.assertEqual(rows[1][3], "Tool error")
