"""Regression tests for SPDX expression parsing and compatibility."""
import unittest

from check_licenses import Parser


class LicenseExpressionTests(unittest.TestCase):
    def test_audited_exception(self):
        self.assertTrue(Parser("Apache-2.0 WITH LLVM-exception").parse())
        self.assertTrue(Parser("Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT").parse())

    def test_unapproved_exception_pairs(self):
        unknown = "Apache-2.0 WITH Unknown-exception"
        for expression, expected in (
            (unknown, False),
            ("MIT WITH LLVM-exception", False),
            (f"{unknown} OR MIT", True),
            (f"MIT OR {unknown}", True),
            (f"{unknown} OR GPL-2.0-only", False),
            (f"{unknown} AND MIT", False),
            (f"MIT AND {unknown}", False),
        ):
            with self.subTest(expression=expression):
                self.assertEqual(Parser(expression).parse(), expected)

    def test_parentheses_and_slashes(self):
        self.assertTrue(Parser("MIT/Apache-2.0").parse())
        self.assertTrue(Parser("Apache-2.0 WITH LLVM-exception AND (MIT/GPL-2.0-only)").parse())
        self.assertFalse(Parser("(MIT/Apache-2.0) AND GPL-2.0-only").parse())

    def test_disallowed_license(self):
        self.assertFalse(Parser("GPL-2.0-only").parse())

    def test_malformed_expressions(self):
        for expression in (
            "",
            "MIT WITH",
            "MIT WITH OR Apache-2.0",
            "WITH LLVM-exception",
            "(MIT",
            "MIT OR",
            "MIT AND",
            "MIT@",
            "MIT@1",
            "MIT OR )",
            "MIT OR (Apache-2.0",
            "MIT OR Apache-2.0 WITH",
            "MIT OR Apache-2.0 WITH LLVM-exception@1",
        ):
            with self.subTest(expression=expression):
                self.assertFalse(Parser(expression).parse())


if __name__ == "__main__":
    unittest.main()
