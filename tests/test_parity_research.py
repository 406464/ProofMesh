"""Mathematical checks for the offline parity research harness."""

import importlib.util
import contextlib
import io
import json
import math
import os
import tempfile
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
MODULE = ROOT / "scripts" / "parity_research.py"
SPEC = importlib.util.spec_from_file_location("parity_research", MODULE)
research = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(research)


class ParityResearchTests(unittest.TestCase):
    def assert_nested_report_equal(self, actual, expected):
        if isinstance(actual, float) and isinstance(expected, (float, int)):
            self.assertTrue(math.isclose(actual, expected, rel_tol=1e-12, abs_tol=1e-9))
        elif isinstance(actual, dict):
            self.assertEqual(actual.keys(), expected.keys())
            for key in actual:
                self.assert_nested_report_equal(actual[key], expected[key])
        elif isinstance(actual, list):
            self.assertEqual(len(actual), len(expected))
            for left, right in zip(actual, expected, strict=True):
                self.assert_nested_report_equal(left, right)
        else:
            self.assertEqual(actual, expected)

    def test_liouville_and_prime_tables_have_known_values(self):
        spf, lam = research.arithmetic_tables(30)
        self.assertEqual([lam[n] for n in (1, 2, 3, 4, 6, 8, 12, 30)],
                         [1, -1, -1, 1, 1, -1, -1, -1])
        self.assertEqual([n for n in range(2, 31) if spf[n] == n],
                         [2, 3, 5, 7, 11, 13, 17, 19, 23, 29])

    def test_comparison_uses_same_local_condition_and_matched_mass(self):
        spf, lam = research.arithmetic_tables(20)
        row = research.row(20, spf, lam)
        self.assertEqual(row["prime_count"], 7)
        self.assertGreater(row["nu_plus_mass"], 0)
        self.assertAlmostEqual(row["nu_plus_scale_to_prime_mass"] * row["nu_plus_mass"],
                               row["prime_log_mass"])
        self.assertLessEqual(abs(row["prime_signed_mean"]), 1)
        self.assertLessEqual(abs(row["nu_plus_signed_mean"]), 1)

    def test_report_is_deterministic_and_never_promotes_numerics(self):
        path = ROOT / "docs" / "research" / "prime_liouville_shift.json"
        first = research.run(path)
        self.assertEqual(first, research.run(path))
        fixture = json.loads((ROOT / "docs" / "research" /
                              "prime_liouville_shift.report.json").read_text(encoding="utf-8"))
        self.assertEqual({k: v for k, v in first.items() if k != "rows"},
                         {k: v for k, v in fixture.items() if k != "rows"})
        for actual, expected in zip(first["rows"], fixture["rows"], strict=True):
            self.assertEqual({k: v for k, v in actual.items() if not isinstance(v, float)},
                             {k: v for k, v in expected.items() if not isinstance(v, float)})
            for key, value in actual.items():
                if isinstance(value, float):
                    self.assertTrue(math.isclose(value, expected[key], rel_tol=1e-12,
                                                  abs_tol=1e-9), key)
        self.assertEqual(first["proof_status"], "numerical")
        self.assertEqual(len(first["rows"]), 4)
        self.assertIn("No deduction", first["deduction"])
        self.assertIn("1.9", first["required_saving"])
        catalog = research.catalog_payload(first, revision="a" * 40,
                                           lean_toolchain="leanprover/lean4:v4.36.0")
        self.assertEqual(catalog["entries"][0]["kind"], "research")
        self.assertNotIn("import", catalog["entries"][0])
        self.assertIn("Finset", catalog["entries"][1]["checked_signature"])
        self.assertNotIn("import", catalog["entries"][1])
        self.assertEqual(len(catalog["entries"][0]["report_sha256"]), 64)

    def test_rejects_false_proof_status_and_bad_quantifiers(self):
        original = json.loads((ROOT / "docs" / "research" /
                               "prime_liouville_shift.json").read_text())
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "candidate.json"
            original["proof_status"] = "proved"
            path.write_text(json.dumps(original))
            with self.assertRaisesRegex(ValueError, "numerical"):
                research.run(path)
            original["proof_status"] = "numerical"
            original["even_n"] = [11]
            path.write_text(json.dumps(original))
            with self.assertRaisesRegex(ValueError, "even_n"):
                research.run(path)

    def test_rough_control_excludes_small_factors_and_primes(self):
        spf, lam = research.arithmetic_tables(150)
        pairs, _ = research._reflection(150, spf, lam, [1, 2, 5, 7], {}, float("inf"))
        self.assertEqual(pairs[2][0][1], pairs[2][1][1])
        self.assertGreater(pairs[2][1][1], pairs[2][2][1])
        self.assertGreater(pairs[2][2][1], pairs[2][3][1])

    def test_sieve_obeys_experiment_deadline(self):
        with self.assertRaises(TimeoutError):
            research.arithmetic_tables(100000, deadline=0)
        with self.assertRaises(TimeoutError):
            research.run(ROOT / "docs" / "research" / "prime_liouville_shift.json",
                         deadline=0)

    def test_bilinear_checks_deadline_on_first_outer_iteration(self):
        spf, lam = research.arithmetic_tables(10000)
        spec = {"m_exp": 0.35, "alpha": "mod3", "beta": "liouville"}
        with self.assertRaises(TimeoutError):
            research._bilinear(10000, spf, lam, 0, spec, deadline=0)

    def test_entropy_windows_do_not_double_count(self):
        spf, lam = research.arithmetic_tables(10000)
        _, detail = research._entropy(10000, spf, lam, 3,
                                      {"window": 4096, "offset": 2},
                                      deadline=float("inf"))
        intervals = detail["effective_windows"]
        self.assertTrue(all(left[1] <= right[0]
                            for left, right in zip(intervals, intervals[1:])))
        self.assertLessEqual(sum(end - begin for begin, end in intervals), 10000)
        _, small_detail = research._entropy(1000, spf, lam, 3,
                                            {"window": 4096, "offset": 2},
                                            deadline=float("inf"))
        self.assertEqual(small_detail["effective_windows"][0][0], 3)

    def test_invalid_probe_options_are_per_file_batch_errors(self):
        original = json.loads((ROOT / "docs" / "research" /
                               "reflection_mobius.v02.json").read_text(encoding="utf-8"))
        original["even_n"] = [100, 102, 104, 106]
        with tempfile.TemporaryDirectory() as directory:
            folder = Path(directory)
            (folder / "valid.json").write_text(json.dumps(original), encoding="utf-8")
            cases = {
                "missing_probe.json": {"probe_type": None},
                "wrong_mode.json": {"mode": "prime_liouville_shift"},
                "bad_shift.json": {"shift": "bad"},
                "bilinear_shift.json": {"probe_type": "bilinear_type2", "shift": 10**9},
                "bad_exponent.json": {"probe_type": "bilinear_type2", "m_exp": "0.35"},
                "infinite_exponent.json": {"probe_type": "bilinear_type2", "m_exp": float("inf")},
                "duplicate_rough.json": {"roughness_exp": [0.25, 0.25]},
                "nonfinite_rough.json": {"roughness_exp": [float("nan")]},
                "too_many_rough.json": {"roughness_exp": [i / 100 for i in range(1, 11)]},
            }
            for filename, changes in cases.items():
                candidate = original.copy()
                candidate.update(changes)
                if changes.get("probe_type", "present") is None:
                    candidate.pop("probe_type")
                (folder / filename).write_text(json.dumps(candidate), encoding="utf-8")
            with contextlib.redirect_stdout(io.StringIO()):
                research.main(["--batch-dir", str(folder), "--out-dir", str(folder)])
            index = json.loads((folder / "index.json").read_text(encoding="utf-8"))
            self.assertEqual(len(index), len(cases) + 1)
            self.assertEqual(sum("error" in item for item in index), len(cases))
            with contextlib.redirect_stdout(io.StringIO()):
                research.main(["--batch-dir", str(folder), "--out-dir", str(folder)])
            second = json.loads((folder / "index.json").read_text(encoding="utf-8"))
            self.assertEqual(index, second)

    def test_three_probe_baselines_are_finite_negative_findings(self):
        for name in research.PROBES:
            with self.subTest(name=name):
                config = ROOT / "docs" / "research" / f"{name}.v02.json"
                report = research.run(config)
                fixture = json.loads((ROOT / "docs" / "research" /
                                      f"{name}.v02.report.json").read_text(encoding="utf-8"))
                self.assert_nested_report_equal(report, fixture)
                self.assertEqual(report["probe_type"], name)
                self.assertEqual(report["rough_control_verdict"], "negative_finding")
                self.assertIn("0.15", report["trend_loglog_slope"])
                self.assertIn("0.25", report["trend_loglog_slope"])
                self.assertEqual(report["proof_status"], "numerical")
                self.assertEqual(report["target_node"], "short2_simultaneous_peaks")
                for row in report["rows"]:
                    self.assertGreater(row["prime_mass"], 0)
                    self.assertGreater(row["rough_controls"]["0.25"]["mass"], 0)
                if name == "bilinear_type2":
                    self.assertGreater(report["rows"][-1]["prime_mass"], 10000)
                catalog = research.catalog_payload(report, revision="a" * 40,
                                                   lean_toolchain="leanprover/lean4:v4.36.0")
                entry = catalog["entries"][0]
                self.assertEqual(entry["probe_type"], name)
                self.assertEqual(entry["rough_control_verdict"], "negative_finding")
                self.assertEqual(entry["config_sha256"], report["candidate_sha256"])
                self.assertNotIn("import", entry)

    def test_small_factor_false_discriminator_is_blocked(self):
        spec, sha = research.load_candidate(ROOT / "docs" / "research" /
                                            "reflection_mobius.v02.json")
        spec["statistic"] = "small_factor"
        spec["small_prime_cutoff"] = 5
        report = research.run_probe(spec, sha)
        self.assertEqual(report["rough_control_verdict"], "negative_finding")
        for row in report["rows"]:
            self.assertLess(abs(row["prime_mean"] + 1), 0.01)
            self.assertAlmostEqual(row["rough_controls"]["0.25"]["mean"], -1)
            self.assertGreater(row["global_nu_plus_mean"] - row["prime_mean"], 0.1)

    def test_degenerate_roughness_and_clustered_scales_stay_negative(self):
        spec, sha = research.load_candidate(ROOT / "docs" / "research" /
                                            "reflection_mobius.v02.json")
        spec["even_n"] = [100000, 200000, 500000, 1000000]
        spec["roughness_exp"] = [0.01]
        spec["statistic"] = "small_factor"
        spec["small_prime_cutoff"] = 3
        self.assertEqual(research.run_probe(spec, sha)["rough_control_verdict"],
                         "negative_finding")
        spec["even_n"] = [500000, 500002, 500004, 500006]
        spec["roughness_exp"] = [0.15, 0.25]
        spec["small_prime_cutoff"] = 50
        self.assertEqual(research.run_probe(spec, sha)["rough_control_verdict"],
                         "negative_finding")

    def test_catalog_fields_match_rust_loader_constraints(self):
        original = json.loads((ROOT / "docs" / "research" /
                               "reflection_mobius.v02.json").read_text(encoding="utf-8"))
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "candidate.json"
            for change in ({"id": "bad id!"}, {"statement": "See /etc/passwd"},
                           {"statement": "See (/etc/passwd)"},
                           {"statement": "path=/etc/passwd"},
                           {"statement": "See \\\\host\\share\\x"},
                           {"missing_inputs": [123]},
                           {"missing_inputs": ["duplicate", "duplicate"]},
                           {"id": research.REFERENCE_KIT_ID}):
                candidate = original.copy()
                candidate.update(change)
                path.write_text(json.dumps(candidate), encoding="utf-8")
                if change.get("id") == research.REFERENCE_KIT_ID:
                    spec, sha = research.load_candidate(path)
                    with self.assertRaises(ValueError):
                        research.batch_catalog_payload(
                            [(research.run_probe(spec, sha), None)],
                            revision="a" * 40,
                            lean_toolchain="leanprover/lean4:v4.36.0")
                else:
                    with self.assertRaises(ValueError):
                        research.load_candidate(path)
            with self.assertRaises(ValueError):
                research.catalog_payload(research.run(ROOT / "docs" / "research" /
                                                    "prime_liouville_shift.json"),
                                         revision="a" * 40, lean_toolchain="bad!toolchain")

    def test_batch_isolates_directories_and_duplicate_ids(self):
        original = json.loads((ROOT / "docs" / "research" /
                               "reflection_mobius.v02.json").read_text(encoding="utf-8"))
        original["even_n"] = [100, 102, 104, 106]
        with tempfile.TemporaryDirectory() as directory:
            folder = Path(directory)
            (folder / "one.json").write_text(json.dumps(original), encoding="utf-8")
            (folder / "two.json").write_text(json.dumps(original), encoding="utf-8")
            (folder / "subdir.json").mkdir()
            catalog = folder / "catalog.json"
            args = ["--batch-dir", str(folder), "--out-dir", str(folder),
                    "--catalog-out", str(catalog), "--revision", "a" * 40,
                    "--lean-toolchain", "leanprover/lean4:v4.36.0"]
            with contextlib.redirect_stdout(io.StringIO()):
                research.main(args)
            index = json.loads((folder / "index.json").read_text(encoding="utf-8"))
            self.assertEqual(sum("id" in item for item in index), 1)
            self.assertEqual(sum("error" in item for item in index), 2)
            with contextlib.redirect_stdout(io.StringIO()):
                research.main(args)
            self.assertEqual(index, json.loads((folder / "index.json").read_text()))

    def test_batch_catalog_export_and_cli_flag_guards(self):
        with tempfile.TemporaryDirectory() as directory:
            folder = Path(directory)
            for name in research.PROBES:
                cfg = json.loads((ROOT / "docs" / "research" / f"{name}.v02.json").read_text(encoding="utf-8"))
                cfg["even_n"] = [100, 102, 104, 106]
                (folder / f"{name}.json").write_text(json.dumps(cfg), encoding="utf-8")
            out_dir = folder / "out"
            catalog_path = folder / "catalog.json"
            with contextlib.redirect_stdout(io.StringIO()):
                research.main([
                    "--batch-dir", str(folder),
                    "--out-dir", str(out_dir),
                    "--catalog-out", str(catalog_path),
                    "--revision", "a" * 40,
                    "--lean-toolchain", "leanprover/lean4:v4.36.0",
                ])
            catalog = json.loads(catalog_path.read_text(encoding="utf-8"))
            research_entries = [e for e in catalog["entries"] if e["kind"] == "research"]
            self.assertEqual(len(research_entries), 3)
            self.assertEqual({e["probe_type"] for e in research_entries}, set(research.PROBES))
            for entry in research_entries:
                self.assertEqual(entry["rough_control_verdict"], "negative_finding")
                self.assertEqual(len(entry["config_sha256"]), 64)
                self.assertNotIn("import", entry)
            with contextlib.redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit):
                    research.main(["--batch-dir", str(folder), "--out-dir", str(out_dir), "--out", str(folder / "x.json")])
            with contextlib.redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit):
                    research.main(["--batch-dir", str(folder), "--out-dir", str(out_dir), "--revision", "a" * 40])

    def test_single_file_catalog_skips_parent_relative_report_path(self):
        with tempfile.TemporaryDirectory() as directory:
            folder = Path(directory)
            candidate = folder / "candidate.json"
            cfg = json.loads((ROOT / "docs" / "research" / "reflection_mobius.v02.json").read_text(encoding="utf-8"))
            cfg["even_n"] = [100, 102, 104, 106]
            candidate.write_text(json.dumps(cfg), encoding="utf-8")
            catalog_path = folder / "catalog.json"
            out_dir = folder / "out"
            out_dir.mkdir()
            previous_cwd = os.getcwd()
            os.chdir(out_dir)
            try:
                research.main([
                    str(candidate),
                    "--out", "../report.json",
                    "--catalog-out", str(catalog_path),
                    "--revision", "a" * 40,
                    "--lean-toolchain", "leanprover/lean4:v4.36.0",
                ])
            finally:
                os.chdir(previous_cwd)
            catalog = json.loads(catalog_path.read_text(encoding="utf-8"))
            research_entries = [entry for entry in catalog["entries"] if entry["kind"] == "research"]
            self.assertEqual(len(research_entries), 1)
            self.assertNotIn("report_path", research_entries[0])


if __name__ == "__main__":
    unittest.main()
