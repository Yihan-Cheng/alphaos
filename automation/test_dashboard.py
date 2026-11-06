#!/usr/bin/env python3
"""Fast data-contract tests; no kernel build, guest run or network."""
import copy
import json
from pathlib import Path
import tempfile
import unittest
import update_dashboard as dashboard

ROOT=Path(__file__).resolve().parents[1]

class DashboardContracts(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.plan=json.loads((ROOT/dashboard.PLAN).read_text())
        cls.data=json.loads((ROOT/dashboard.OUTPUT).read_text())

    def test_published_snapshot_valid_without_raw_evidence_reads(self):
        dashboard.validate(self.data,self.plan)

    def test_incomplete_plan_cannot_claim_acceptance_percent(self):
        data=copy.deepcopy(self.data);data['overall']['acceptancePercent']=40
        with self.assertRaises(ValueError):dashboard.validate(data,self.plan)

    def test_architecture_pass_cannot_cover_other_architecture(self):
        data=copy.deepcopy(self.data);item=data['modules'][0]['acceptanceItems'][0]
        item['perArchitecture']['riscv64']['status']='PASS';item['perArchitecture']['loongarch64']['status']='NOT_RUN';item['status']='PASS'
        with self.assertRaises(ValueError):dashboard.validate(data,self.plan)

    def test_pass_needs_evidence_and_date(self):
        data=copy.deepcopy(self.data);item=data['modules'][0]['acceptanceItems'][0];item['verifiedAt']=None;item['status']='PASS'
        for result in item['perArchitecture'].values():result['status']='PASS'
        with self.assertRaises(ValueError):dashboard.validate(data,self.plan)

    def test_weight_redistribution_is_not_silent(self):
        data=copy.deepcopy(self.data);data['modules'][0]['weight']+=1;data['modules'][1]['weight']-=1
        with self.assertRaises(ValueError):dashboard.validate(data,self.plan)

    def test_critical_items_cap_estimate_below_100(self):
        modules=[{'weight':100,'estimatedPercent':100}]
        self.assertEqual(dashboard.estimate(modules,5,True),(100.0,95))
        self.assertEqual(dashboard.estimate(modules,5,False),(100.0,100))

    def test_only_pass_weights_count(self):
        items=[{'status':s,'weight':20} for s in ['PASS','FAIL','NOT_RUN','UNKNOWN','BLOCKED']]
        self.assertEqual(dashboard.accepted_percent(items,True),20)
        self.assertIsNone(dashboard.accepted_percent(items,False))

    def test_unrun_is_null_not_zero(self):
        data=copy.deepcopy(self.data);metric=next(m for m in data['metrics'] if m['id']=='official_tests');metric['value']=0
        with self.assertRaises(ValueError):dashboard.validate(data,self.plan)

    def test_history_cannot_advance_stage_by_date(self):
        future=dashboard.generate(ROOT,self.plan,now='2099-01-01T00:00:00+08:00')
        context=json.loads((ROOT/self.plan['stageSource']['path']).read_text())
        actual=dashboard.pointer(context,self.plan['stageSource']['pointer'])['stage']
        self.assertEqual(future['stage'],actual)
        self.assertEqual(future['targetDateStatus'],'HISTORICAL_PLAN_NOT_CURRENT_COMMITMENT')
        self.assertIsNone(future['currentCommittedTargetDate'])

    def test_missing_raw_evidence_is_unknown(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp);(root/'index.json').write_text('{"evidence":"missing.json"}')
            plan={'observations':{'x':{'source':{'path':'index.json'},'date':'2026-11-06','kind':'exact','expected':'PASS'}}}
            state,_,_,_=dashboard.observation(plan,dashboard.Evidence(root),'x','riscv64',None,True)
            self.assertEqual(state,'UNKNOWN')

    def test_changed_baseline_cannot_reuse_pass(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp);(root/'index.json').write_text('{"evidence":"raw.json"}');(root/'raw.json').write_text('{"status":"PASS"}')
            plan={'observations':{'x':{'source':{'path':'index.json'},'date':'2026-11-06','kind':'exact','expected':'PASS','baseline':True}}}
            state,_,_,_=dashboard.observation(plan,dashboard.Evidence(root),'x','riscv64',None,False)
            self.assertEqual(state,'UNKNOWN')

    def test_downgrade_reason_retained(self):
        previous=copy.deepcopy(self.data);previous['modules'][0]['acceptanceItems'][0]['status']='PASS'
        modules=copy.deepcopy(previous['modules']);item=modules[0]['acceptanceItems'][0];item['status']='UNKNOWN';item['note']='源码变化'
        changes=dashboard.changes(previous,modules,self.data['overall']['percent'],'2026-11-06')
        self.assertEqual(changes[0]['kind'],'EVIDENCE_STATUS_CHANGE');self.assertEqual(changes[0]['reason'],'源码变化')

    def test_metric_totals_cannot_be_fabricated(self):
        data=copy.deepcopy(self.data);metric=next(m for m in data['metrics'] if m['id']=='regression');metric['value']=29
        with self.assertRaises(ValueError):dashboard.validate(data,self.plan)

    def test_controlled_e2e_cannot_pass_before_real_gates(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp);path=root/'docs/baseline/stage4-preparation.json';path.parent.mkdir(parents=True)
            record={'date':'2026-11-06','gates':{a:{g:'NOT_RUN' for g in ('G-B1','G-B2','G-B3')} for a in dashboard.ARCHES},'controlled_b_e2e':{'riscv64':{'status':'PASS','evidence':'fake.json'}}}
            path.write_text(json.dumps(record))
            state,_,_,_=dashboard.controlled_e2e(dashboard.Evidence(root),record,'riscv64')
            self.assertEqual(state,'UNKNOWN')

    def test_external_source_paths_rejected(self):
        with self.assertRaises(ValueError):dashboard.local(ROOT,'../secret.json')

if __name__=='__main__':unittest.main(verbosity=2)
