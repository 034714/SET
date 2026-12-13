from copy import deepcopy
import pandas as pd
from sim import cards as K
from sim.card_features import features, similarity
from sim.environment_stats import environment_stats


CYCLE = '震荡区间'
CTX = {'symbol': 'BTCUSDT', 'flow': {'imbalance': .65, 'delta': 32},
       'profile': {'location': 'above_vah'}, 'events': ['breakout'],
       'options': {'expiries': [{'atm_iv': .4, 'rr25': -.08, 'hours_to_expiry': 12}]},
       'book': {'quality': 'live', 'obi': .3}}


def episode():
    return {'episode_id': 'a', 'cycle': CYCLE, 'real_time_start': 1000,
            'gross_R': 2, 'cost_R': .1, 'net_R': 1.9, 'result_R': 1.9,
            'steps': [
                {'bar_index': 0, 'decision': {'action': 'place_limit'}, 'extra': {'applied': False}},
                {'bar_index': 1, 'decision': {'action': 'place_stop', 'side': 'buy',
                  'flow_effect': '等待确认', 'market_context': deepcopy(CTX)},
                 'extra': {'counterfactual': {'delta_R': 1.5}}},
                {'bar_index': 2, 'decision': {'action': 'filled'}},
                {'bar_index': 3, 'decision': {'action': 'modify'},
                 'extra': {'counterfactual': {'delta_R': -.3}}}]}


def test_extract_and_render(monkeypatch):
    monkeypatch.setattr(K.D, 'h1_closed_before', lambda *args: pd.DataFrame())
    df = pd.DataFrame({'time': [1000, 1900, 2800, 3700], 'open': 3, 'high': 4, 'low': 2, 'close': 3})
    ep = episode()
    cards = K.extract_cards_from_episode(ep, df)
    ep['steps'][1]['decision']['market_context'].clear()
    entry, modify = cards
    assert entry['market_context'] == CTX and entry['flow_effect'] == '等待确认'
    assert entry['result']['net_R'] == 1.9 and entry['result']['cost_R'] == .1
    assert modify['counterfactual']['delta_R'] == -.3 and not modify['market_context']
    monkeypatch.setattr(K, 'load_cards', lambda _: cards)
    text = K.make_provider()(CYCLE, None, CTX)
    assert '等待确认' in text and 'above_vah' in text and '-0.3R' in text


def test_ranking_legacy_and_time_guards(monkeypatch):
    monkeypatch.setattr(K.C, 'CARDS_PER_SIDE', 1)
    now = 1_700_000_000
    def card(r, ctx, end=now-500000):
        return {'meta': {'real_time_start': end-2000, 'end_time': end}, 'result': {'R': r}, 'market_context': ctx}
    old = card(15, {})
    del old['market_context']
    near, loss = card(1, CTX), card(-1, CTX)
    pool = [old, card(2, {'flow': {'imbalance': -.9}}), card(3, dict(CTX, symbol='ETHUSDT')),
            card(4, CTX, now+500000), card(5, CTX, now-1), near, loss]
    monkeypatch.setattr(K, 'load_cards', lambda _: pool)
    # 时间窗排除已关闭：刚结束的卡也参与排序；结束时间在未来的卡仍然不发。
    picked = K.pick_cards(CYCLE, now, CTX)
    assert picked == [card(5, CTX, now-1), loss]
    assert card(4, CTX, now+500000) not in picked
    assert K.pick_cards(CYCLE, now) == [old, loss]
    assert similarity(features(CTX), features(CTX)) == 1
    assert not features({'book': {'quality': 'stale', 'obi': 1}, 'flow': {'available': False, 'delta': 1}})


def test_raw_episode_stats_deduplicate_and_use_filled_entry():
    a, b = episode(), episode()
    b.update(episode_id='b', result_R=-1, net_R=-1)
    b['steps'][:0] = [{'decision': {'action': 'place_limit'}}, {'decision': {'action': 'cancel'}}]
    stats = environment_stats([a, b, a, dict(a, episode_id='c', steps=[])])
    assert all(row['count'] == 2 and row['win_rate'] == .5 and row['mean_R'] == .45 for row in stats)
    assert ('profile.location', 'above_vah') in {(r['dimension'], r['value']) for r in stats}
    assert ('options.rr25', 'negative') in {(r['dimension'], r['value']) for r in stats}
