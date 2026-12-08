#!/usr/bin/env python3
"""Fail when a resolved Rust dependency lacks an auditable GPLv3-compatible SPDX expression."""
import json
import re
import subprocess
import sys

ALLOWED = {
    "MIT", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "ISC", "Zlib",
    "Unicode-3.0", "Unlicense", "CC0-1.0", "GPL-3.0-only", "GPL-3.0-or-later",
}
TOKEN = re.compile(r"\(|\)|\bAND\b|\bOR\b|\bWITH\b|[A-Za-z0-9.+-]+")


class Parser:
    def __init__(self, expression):
        self.tokens = TOKEN.findall(expression.replace("/", " OR "))
        self.position = 0

    def parse(self):
        compatible = self.parse_or()
        return compatible and self.position == len(self.tokens)

    def parse_or(self):
        compatible = self.parse_and()
        while self.peek("OR"):
            self.position += 1
            compatible = self.parse_and() or compatible
        return compatible

    def parse_and(self):
        compatible = self.parse_atom()
        while self.peek("AND"):
            self.position += 1
            compatible = self.parse_atom() and compatible
        return compatible

    def parse_atom(self):
        if self.peek("("):
            self.position += 1
            value = self.parse_or()
            if not self.peek(")"):
                self.position = len(self.tokens)
                return False
            self.position += 1
            return value
        if self.position >= len(self.tokens):
            return False
        identifier = self.tokens[self.position]
        self.position += 1
        if identifier == "WITH":
            if self.position < len(self.tokens):
                self.position += 1
            return False
        return identifier in ALLOWED

    def peek(self, token):
        return self.position < len(self.tokens) and self.tokens[self.position] == token


def main():
    result = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked", "--all-features"],
        check=True, capture_output=True, text=True, encoding="utf-8",
    )
    metadata = json.loads(result.stdout)
    failures = []
    reviewed = []
    for package in metadata["packages"]:
        license_text = package.get("license")
        if not license_text or not Parser(license_text).parse():
            failures.append(f"{package['name']} {package['version']}: review required ({license_text or 'missing SPDX expression'})")
        else:
            reviewed.append(f"{package['name']} {package['version']}: {license_text}")
    print(f"Reviewed {len(reviewed)} resolved packages for GPL-3.0-only compatibility.")
    for message in failures:
        print(message, file=sys.stderr)
    if failures:
        return 1
    print("All resolved SPDX expressions passed the configured compatibility allowlist.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
