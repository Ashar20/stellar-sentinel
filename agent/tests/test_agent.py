import os
import sys
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", ".."))
from agent import chain, ed25519, market, policy

G = "GBDC5WIPXO7L6YNSX3RZQ3MLVFWRRSV4DLQLTQSZQ6N7TWWTOWXDMRX6"
C = "CDCEFH6MW2B6FMMZNIUUDEJUSLRQS4QYZ5NUHJN5W5IHEW6KL7J47HGL"


class Ed25519(unittest.TestCase):
    def test_rfc8032_vectors(self):
        seed = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
        self.assertEqual(ed25519.public_key(seed).hex(), "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")
        self.assertEqual(ed25519.sign(seed, b"").hex(),
                         "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b")


class Message(unittest.TestCase):
    def test_address_xdr_layout(self):
        self.assertEqual(len(chain.address_xdr(G)), 44)
        self.assertEqual(len(chain.address_xdr(C)), 40)
        self.assertEqual(chain.address_xdr(G)[:12].hex(), "000000120000000000000000")
        self.assertEqual(chain.address_xdr(C)[:8].hex(), "0000001200000001")

    def test_quote_message_length_and_prefix(self):
        q = dict(guardian=G, premium=1, bond=2, advance_cap=3, deadline_secs=4, term_secs=5, expiry=6, nonce=7)
        m = chain.quote_message(C, G, q, bytes(32))
        self.assertTrue(m.startswith(b"SNTL-QUOTE-2"))
        self.assertEqual(len(m), 12 + 32 + 40 + 44 + 44 + 32 + 3 * 16 + 4 * 8)
        self.assertEqual(m[-8:], (7).to_bytes(8, "big"))


    def test_network_id_is_the_passphrase_hash_and_changes_the_message(self):
        self.assertEqual(chain.network_id().hex(),
                         "cee0302d59844d32bdca915c8203dd44b33fbb7edc19051ea37abedf28ecd472")
        q = dict(guardian=G, premium=1, bond=2, advance_cap=3, deadline_secs=4, term_secs=5, expiry=6, nonce=7)
        other = chain.network_id("Public Global Stellar Network ; September 2015")
        self.assertNotEqual(chain.quote_message(C, G, q, bytes(32)), chain.quote_message(C, G, q, bytes(32), other))


class Pricing(unittest.TestCase):
    def test_riskier_guardian_charges_more(self):
        market._vol_cache.update(v=(0.05, "test"), t=10**12)
        base = market.PROFILES["aurora"]
        cheap, _ = market.price_premium(dict(base, k=0.3), 500, 3600)
        dear, _ = market.price_premium(dict(base, k=0.9), 500, 3600)
        self.assertLess(cheap, dear)

    def test_bigger_advance_limit_costs_more(self):
        base = market.PROFILES["aurora"]
        self.assertLess(market.price_premium(dict(base, advance_cap=50), 500, 3600)[0],
                        market.price_premium(dict(base, advance_cap=200), 500, 3600)[0])

    def test_pick_takes_cheapest_with_enough_advance(self):
        def q(prem, adv):
            return dict(ok=True, guardian="g", quote=dict(premium=str(prem), bond="1", advance_cap=str(adv)))
        quotes = [q(300, 100), q(200, 10), dict(ok=False, reason="no")]
        self.assertEqual(market.pick(quotes)["quote"]["premium"], "200")
        self.assertEqual(market.pick(quotes, need_advance=50)["quote"]["premium"], "300")
        self.assertIsNone(market.pick(quotes, need_advance=500))


class Economics(unittest.TestCase):
    def test_premium_covers_the_expected_advance_loss(self):
        market._vol_cache.update(v=(0.03, "test"), t=10**12)
        for name, prof in market.PROFILES.items():
            premium, _ = market.price_premium(prof, 500, 3600)
            self.assertGreaterEqual(premium, prof["advance_cap"] * market.ADVANCE_DEFAULT_RISK, name)

    def test_longer_terms_cost_more(self):
        market._vol_cache.update(v=(0.03, "test"), t=10**12)
        p = market.PROFILES["aurora"]
        self.assertLess(market.price_premium(p, 500, 3600)[0], market.price_premium(p, 500, 7 * 86400)[0])


class Policy(unittest.TestCase):
    base = dict(trigger=1.3, bond=20, slash_bps=5000)

    def test_waits_while_healthy(self):
        d = policy.decide(hf=1.6, plan=None, guardian_free=50, **self.base)
        self.assertEqual(d.code, policy.WAIT)

    def test_acts_when_below_trigger_and_affordable(self):
        d = policy.decide(hf=1.21, plan=dict(total=192, advance=70, fee=1), guardian_free=100, **self.base)
        self.assertEqual(d.code, policy.ACT)
        self.assertIn("refusing would risk", d.memo())

    def test_refuses_when_it_cannot_fund_the_advance(self):
        d = policy.decide(hf=1.21, plan=dict(total=192, advance=70, fee=1), guardian_free=10, **self.base)
        self.assertEqual(d.code, policy.REFUSE_FUNDS)

    def test_refuses_an_advance_into_a_collapsing_position(self):
        d = policy.decide(hf=1.01, plan=dict(total=192, advance=70, fee=1), guardian_free=100, **self.base)
        self.assertEqual(d.code, policy.REFUSE_UNSAFE)

    def test_refuses_when_acting_loses_more_than_a_slash(self):
        p = policy.Params(default_risk=1.0)  # assume every advance is lost
        d = policy.decide(hf=1.2, plan=dict(total=500, advance=400, fee=1), guardian_free=1000,
                          params=p, trigger=1.3, bond=20, slash_bps=5000)
        self.assertEqual(d.code, policy.REFUSE_COST)

    def test_small_advance_at_low_health_is_still_acted_on(self):
        # refusing costs a 10 USDC slash, losing half of a 4 USDC advance costs 2: act
        d = policy.decide(hf=1.01, plan=dict(total=100, advance=4, fee=1), guardian_free=100, **self.base)
        self.assertEqual(d.code, policy.ACT)

    def test_unsafe_refusal_explains_itself(self):
        d = policy.decide(hf=1.01, plan=dict(total=192, advance=70, fee=1), guardian_free=100, **self.base)
        self.assertIn("likely lost", d.memo())
        self.assertLessEqual(len(d.memo()), 200)

    def test_buffer_only_rescue_is_not_refused_in_a_deep_drop(self):
        d = policy.decide(hf=1.01, plan=dict(total=100, advance=0, fee=1), guardian_free=0, **self.base)
        self.assertEqual(d.code, policy.ACT)


if __name__ == "__main__":
    unittest.main()
