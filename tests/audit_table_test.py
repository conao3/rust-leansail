import unittest

from audit_table import audited, differences

OUTPUT = """info: Audit/Example.lean:4:0: theorems, run on the original functions:
  T1 example_theorem: 2/2 all inputs satisfy the hypotheses

mutant                    T1   verdict
first := fun _ => false   x    killed
first: 4:11: && to ||     x    killed

2 mutants: 2 killed, 0 holes, 0 untested, 0 equivalent, 0 timed out, 0 stillborn
info: Audit/Example.lean:5:0: theorems, run on the original functions:

mutant                    T1   verdict
second: 5:1: add | .a     x    killed
second: 5:1: add | .b          stillborn

2 mutants: 1 killed, 0 holes, 0 untested, 0 equivalent, 0 timed out, 1 stillborn
"""
DOCUMENT = """The audit covers
4 mutants: 3 refuted, 0 holes, 0 untested, 0 equivalent, 0 timed out and
1 rejected during typechecking.

| Function | Mutants | Refuted | Equivalent | Rejected during typechecking |
| --- | ---: | ---: | ---: | ---: |
| `first` | 2 | 2 | 0 | 0 |
| `second` | 2 | 1 | 0 | 1 |
"""


class AuditTableTests(unittest.TestCase):
    def test_results_are_attributed_to_their_function(self):
        self.assertEqual(
            audited(OUTPUT),
            {"first": (2, 2, 0, 0, 0, 0, 0), "second": (2, 1, 0, 0, 0, 0, 1)},
        )
        self.assertEqual(differences(OUTPUT, DOCUMENT), [])

    def test_every_mismatch_is_reported(self):
        for before, after, reported in [
            ("| `first` | 2 | 2 |", "| `first` | 3 | 2 |", "first"),
            ("| `second` | 2 | 1 | 0 | 1 |\n", "", "second"),
            ("4 mutants", "5 mutants", "total"),
        ]:
            problems = differences(OUTPUT, DOCUMENT.replace(before, after))
            self.assertEqual(len(problems), 1, problems)
            self.assertTrue(problems[0].startswith(reported), problems)

    def test_missing_output_is_an_error(self):
        self.assertTrue(differences("", DOCUMENT))


if __name__ == "__main__":
    unittest.main()
