"""Regression checks for the Linux opt-in inventory gate."""

import importlib.util
from pathlib import Path
import unittest


SPEC = importlib.util.spec_from_file_location(
    "linux_opt_in", Path(__file__).resolve().parents[2] / "scripts/linux-opt-in.py"
)
opt_in = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(opt_in)


class ShardInventory(unittest.TestCase):
    def test_partition_rejects_gaps_overlap_and_unknown_tests(self):
        full = {("local", "matrix"), ("platform", "privileged"), ("platform", "excluded")}
        privileged = {("platform", "privileged")}
        excluded = {("platform", "excluded")}
        opt_in.validate_partition(full, {"matrix": {"local": {"matrix"}}}, privileged, excluded)
        for assignment in ({}, {"local": {"matrix", "unknown"}},
                           {"local": {"matrix"}, "platform": {"privileged"}}):
            with self.subTest(assignment=assignment), self.assertRaisesRegex(
                SystemExit, "do not partition"
            ):
                opt_in.validate_partition(full, {"matrix": assignment}, privileged, excluded)
