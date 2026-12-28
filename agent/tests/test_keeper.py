import os
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", ".."))
from agent import keeper

ME = "GME"
S7 = 10_000_000


def fake_chain(hf, plan, free=100, policy_guardian=ME):
    sent = []

    def view(contract, key, fn, **kw):
        return {
            "policy": {"guardian": policy_guardian, "bond": str(20 * S7)} if policy_guardian else None,
            "settings": {"trigger_hf": str(13_000_000)},
            "state": {},
            "health": str(int(hf * S7)),
            "preview_rescue": {k: str(int(v * S7)) for k, v in plan.items()} if plan else None,
            "balance": str(int(free * S7)),
            "get_config": {"slash_bps": 5000},
        }[fn] if fn != "preview_rescue" or plan else (_ for _ in ()).throw(keeper.ChainError("none"))

    def send(contract, key, fn, **kw):
        sent.append((fn, kw))
        return "https://stellar.expert/explorer/testnet/tx/abc"

    return view, send, sent


class Tick(unittest.TestCase):
    def run_tick(self, **kw):
        view, send, sent = fake_chain(**kw)
        with mock.patch.object(keeper, "view", view), mock.patch.object(keeper, "send", send), \
                mock.patch.object(keeper, "key_address", lambda k: ME), \
                mock.patch.object(keeper, "_latest_ledger", lambda: 1000), \
                tempfile.TemporaryDirectory() as d:
            out = keeper.tick(contract="C", owner="GO", key="k", token="T", ledger=os.path.join(d, "l"), echo=lambda *a: None)
        return out, sent

    def test_healthy_position_sends_nothing(self):
        out, sent = self.run_tick(hf=1.6, plan=None)
        self.assertEqual((out["action"], sent), ("wait", []))

    def test_other_guardians_policy_is_not_touched(self):
        out, sent = self.run_tick(hf=1.1, plan=dict(total=100, advance=0, fee=1), policy_guardian="GOTHER")
        self.assertEqual((out["action"], sent), ("none", []))

    def test_unhealthy_with_advance_approves_logs_then_rescues(self):
        out, sent = self.run_tick(hf=1.2, plan=dict(total=190, advance=70, fee=1))
        self.assertEqual([f for f, _ in sent], ["log_decision", "approve", "rescue"])
        self.assertGreater(int(dict(sent)["approve"]["amount"]), 70 * S7)  # covers the advance with margin

    def test_refusal_is_logged_but_never_rescues(self):
        out, sent = self.run_tick(hf=1.2, plan=dict(total=190, advance=70, fee=1), free=10)
        self.assertTrue(out["action"].startswith("refuse"))
        self.assertEqual([f for f, _ in sent], ["log_decision"])

    def test_buffer_only_rescue_needs_no_approval(self):
        _, sent = self.run_tick(hf=1.2, plan=dict(total=100, advance=0, fee=1))
        self.assertEqual([f for f, _ in sent], ["log_decision", "rescue"])


if __name__ == "__main__":
    unittest.main()
