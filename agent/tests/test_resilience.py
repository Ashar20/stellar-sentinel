import os
import sys
import unittest
from unittest import mock

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", ".."))
from agent import chain, market

S7 = 10_000_000


class Restore(unittest.TestCase):
    def test_an_archived_contract_is_restored_and_the_call_retried(self):
        calls = []

        def fake_cli(args):
            calls.append("cli")
            return (1, "", "HostError: entry archived, restore needed") if len(calls) == 1 else (0, '"ok"\n', "")
        with mock.patch.object(chain, "cli", fake_cli), mock.patch.object(chain, "restore", lambda c, s: calls.append("restore") or True):
            self.assertEqual(chain.view("C", "k", "health"), "ok")
        self.assertEqual(calls, ["cli", "restore", "cli"])

    def test_other_errors_do_not_trigger_a_restore(self):
        with mock.patch.object(chain, "cli", lambda a: (1, "", "Error(Contract, #3)")), \
                mock.patch.object(chain, "restore", lambda c, s: self.fail("restore must not run")):
            with self.assertRaises(chain.ChainError):
                chain.view("C", "k", "health")


def quote_chain(debt="TOKEN", pool="POOL", feed="FEED"):
    def view(contract, key, fn, **kw):
        return {
            "settings": {"trigger_hf": str(13_000_000), "daily_cap": str(300 * S7), "debt_asset": debt, "pool": pool, "feed": feed},
            "get_config": {"stake_token": "TOKEN", "pool": "POOL", "feed": "FEED"},
            "health": str(16_000_000),
            "settings_hash": "00" * 32,
        }[fn]
    return view


class QuoteChecks(unittest.TestCase):
    def quote(self, **kw):
        with mock.patch.object(market, "view", quote_chain(**kw)), mock.patch.object(market, "daily_volatility", lambda: (0.045, "test")), \
                mock.patch.object(market, "quote_message", lambda *a, **k: b"msg"):
            return market.make_quote(name="aurora", guardian="G", contract="C", owner="GO", term_secs=3600, seed=b"\x01" * 32, read_key="k")

    def test_normal_position_is_quoted(self):
        self.assertTrue(self.quote()["ok"])

    def test_a_debt_asset_the_guardian_does_not_hold_is_declined(self):
        q = self.quote(debt="OTHER")
        self.assertFalse(q["ok"])
        self.assertIn("debt asset", q["reason"])

    def test_a_foreign_pool_or_feed_is_declined(self):
        self.assertFalse(self.quote(pool="EVIL")["ok"])
        self.assertFalse(self.quote(feed="EVIL")["ok"])


if __name__ == "__main__":
    unittest.main()
