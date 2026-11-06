#!/usr/bin/env python3
"""Generate the dashboard from explicit engineering records; never run tests or publish.

`make dashboard` writes a snapshot. `--check` validates the published snapshot without
requiring ignored raw evidence on another clone. Weight changes are reviewable config edits.
"""
from pathlib import Path
from decimal import Decimal, ROUND_HALF_UP
from datetime import datetime
from zoneinfo import ZoneInfo
import argparse
import hashlib
import json
import subprocess
import re

ROOT = Path(__file__).resolve().parents[1]
PLAN = 'config/dashboard-plan.json'
OUTPUT = 'docs/dashboard/status.json'
ARCHES = ('riscv64', 'loongarch64')
ITEM_STATES = {'PASS', 'FAIL', 'NOT_RUN', 'UNKNOWN', 'BLOCKED'}
METRIC_IDS = ('architectures', 'syscalls', 'official_tests', 'workflows', 'core_design', 'regression')


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def pointer(value, path):
    for key in path.strip('/').split('/') if path else []:
        key = key.replace('~1', '/').replace('~0', '~')
        value = value[int(key)] if isinstance(value, list) else value[key]
    return value


def local(root, name):
    path = (root / name).resolve()
    if Path(name).is_absolute() or not path.is_relative_to(root.resolve()):
        raise ValueError('Source path must stay inside repository: ' + name)
    return path


def input_names(root):
    names = subprocess.check_output(['git', 'ls-files', '--cached', '--others', '--exclude-standard', '-z'], cwd=root, text=True).split('\0')
    return sorted({n for n in names if n and (n.startswith(('os/', 'hal/', 'third_party/', 'user/', 'utils/')) or n in ('Cargo.toml', 'Cargo.lock', 'rust-toolchain.toml', 'tests/runtime.lock.json')) and local(root, n).is_file()})


def production_hash(root):
    return hashlib.sha256(json.dumps([(n, sha(root/n)) for n in input_names(root)], ensure_ascii=False, separators=(',', ':')).encode()).hexdigest()


def aggregate(states):
    if all(s == 'PASS' for s in states):
        return 'PASS'
    for s in ('FAIL', 'BLOCKED', 'UNKNOWN'):
        if s in states:
            return s
    return 'NOT_RUN'


def estimate(modules, step=5, critical_open=True):
    raw = sum(Decimal(str(m['weight'])) * Decimal(str(m['estimatedPercent'])) / 100 for m in modules)
    displayed = (raw / Decimal(step)).quantize(Decimal('1'), rounding=ROUND_HALF_UP) * step
    if critical_open:
        displayed = min(displayed, Decimal(100-step))
    return float(raw), int(displayed)


def accepted_percent(items, complete):
    if not complete:
        return None
    total = sum(i['weight'] for i in items)
    return round(100 * sum(i['weight'] for i in items if i['status'] == 'PASS') / total, 4)


class Evidence:
    def __init__(self, root):
        self.root, self.sources, self.cache = root, {}, {}

    def read(self, ref, date=None, scope=None):
        name, ptr = ref['path'], ref.get('pointer', '')
        path = local(self.root, name)
        key = name + '#' + ptr
        self.sources[key] = {'path': name, 'pointer': ptr, 'observedAt': date,
                             'scope': scope, 'sha256': sha(path) if path.is_file() else None,
                             'availableLocally': path.is_file(),
                             'availability': 'LOCAL_EVIDENCE_NOT_DISTRIBUTED' if name.startswith('tests/results/') else 'REPOSITORY_FILE'}
        if name not in self.cache:
            self.cache[name] = json.loads(path.read_text())
        return pointer(self.cache[name], ptr)


def observation(plan, ev, name, arch, checks, baseline_ok):
    spec = plan['observations'][name]
    refs = [spec['source'], *spec.get('additionalSources', [])]
    date = spec['date']
    try:
        data = ev.read(refs[0], date, name)
        for ref in refs[1:]:
            ev.read(ref, date, name)
        if spec.get('baseline') and not baseline_ok:
            return 'UNKNOWN', refs, date, '生产输入已变化，历史基线不能自动继承PASS/FAIL'
        if spec['kind'] == 'reported':
            state = spec['result'] if data == spec['expected'] else 'UNKNOWN'
            return state, refs, date, None
        raw_name = data['evidence']
        raw_ref = {'path': raw_name}
        refs.append(raw_ref)
        raw = ev.read(raw_ref, date, name)
        expected_hashes = data.get('sources_sha256', data.get('source_sha256', raw.get('source_sha256', {})))
        for prefix in spec.get('hashPrefixes', []):
            matching = [(p, h) for p, h in expected_hashes.items() if p.startswith(prefix)]
            if not matching or any(not local(ev.root, p).is_file() or sha(local(ev.root, p)) != h for p, h in matching):
                return 'UNKNOWN', refs, date, '原型源码或执行工具已变化/来源指纹缺失，旧结果不自动继承'
        if spec['kind'] == 'boot':
            runs = [r for r in raw['runs'] if r['architecture'] == arch]
            ok = raw['status'] == 'PASS' and len(runs) == 3 and all(r['status'] == 'PASS' and r['exit_code'] == 0 for r in runs)
            for run in runs:
                ref = {'path': run['evidence']}; refs.append(ref)
                child = ev.read(ref, date, name)
                ok = ok and sha(local(ev.root, ref['path'])) == run['result_sha256'] and child['status'] == 'PASS' and child['architecture'] == arch and child['qemu_exit_code'] == 0
        elif spec['kind'] == 'extended':
            cases = [c for c in raw['cases'] if c['architecture'] == arch]
            if len(cases) != 1:
                raise ValueError('Missing or ambiguous architecture run')
            ref = {'path': cases[0]['evidence']}; refs.append(ref)
            child = ev.read(ref, date, name)
            actual = {c['name']: c['passed'] for c in child['checks']}
            ok = child['status'] == 'PASS' and child['architecture'] == arch and child['qemu_exit_code'] == 0 and bool(checks) and all(actual.get(c) is True for c in checks)
        elif spec['kind'] == 'runs':
            ok = raw.get('status') == 'PASS' and all(raw['runs'][k.format(arch=arch)]['status'] == spec['expected'] for k in spec['runKeys'])
            if raw.get('production_unchanged') is not True:
                ok = False
        else:
            ok = raw['status'] == spec['expected']
        return 'PASS' if ok else 'FAIL', refs, date, None
    except (OSError, ValueError, KeyError, TypeError) as exc:
        return 'UNKNOWN', refs, date, f'证据缺失或不可核验: {type(exc).__name__}'


def gate(ev, stage4, name, arch):
    ref = {'path': 'docs/baseline/stage4-preparation.json', 'pointer': f'/gates/{arch}/{name}'}
    state = ev.read(ref, stage4['date'], '受控B门槛，必须实际内核运行')
    # Future PASS needs a real run binding, not a changed flag alone.
    if state == 'PASS':
        binding = stage4.get('gateEvidence', {}).get(arch, {}).get(name)
        if not binding:
            return 'UNKNOWN', [ref], stage4['date'], '门槛PASS缺真实运行证据绑定'
        try:
            result = ev.read(binding, stage4['date'], name)
        except (OSError,ValueError,KeyError):
            return 'UNKNOWN', [ref,binding], stage4['date'], '门槛原始证据缺失'
        if result.get('status') != 'PASS' or result.get('architecture') != arch:
            return 'UNKNOWN', [ref, binding], stage4['date'], '门槛证据不匹配'
        return state, [ref, binding], stage4['date'], None
    return state if state in ITEM_STATES else 'UNKNOWN', [ref], stage4['date'], None


def controlled_e2e(ev,stage4,arch):
    ref={'path':'docs/baseline/stage4-preparation.json','pointer':f'/controlled_b_e2e/{arch}'}
    try:
        record=ev.read(ref,stage4['date'],'受控B完整整合端到端验收')
        state=record['status']
        if state!='PASS':
            return state if state in ITEM_STATES else 'UNKNOWN',[ref],None,'未完成受控B整合端到端验收'
        if not all(gate(ev,stage4,g,arch)[0]=='PASS' for g in ('G-B1','G-B2','G-B3')) or not record.get('evidence'):
            return 'UNKNOWN',[ref],None,'整合PASS缺三门槛或真实运行证据'
        rawref={'path':record['evidence']};raw=ev.read(rawref,record.get('observedAt'),'受控B完整整合端到端验收')
        if raw.get('status')!='PASS' or raw.get('architecture')!=arch or raw.get('scope')!='CONTROLLED_B_INTEGRATED_E2E':
            return 'UNKNOWN',[ref,rawref],None,'整合端到端证据范围不匹配'
        return 'PASS',[ref,rawref],record.get('observedAt'),None
    except (OSError,ValueError,KeyError):
        return 'UNKNOWN',[ref],None,'整合端到端证据缺失'


def changes(previous, modules, percent, now):
    if not previous:
        return [{'observedAt': now, 'kind': 'INITIAL_SNAPSHOT', 'reason': '首次发布；工程粗估与严格验收分列，11/20仅保留原计划属性', 'percent': percent}]
    result = []
    if previous['overall']['percent'] != percent:
        result.append({'observedAt': now, 'kind': 'ESTIMATE_CHANGE', 'before': previous['overall']['percent'], 'after': percent, 'reason': '依据新分项估算/范围或关键未通过项重新计算；不是按日期增长'})
    before = {i['id']: i['status'] for m in previous['modules'] for i in m['acceptanceItems']}
    for m in modules:
        for i in m['acceptanceItems']:
            if i['id'] in before and before[i['id']] != i['status']:
                result.append({'observedAt': now, 'kind': 'EVIDENCE_STATUS_CHANGE', 'id': i['id'], 'before': before[i['id']], 'after': i['status'], 'reason': i.get('note') or '工程证据状态或验收范围变化'})
    return (result + previous.get('recentChanges', []))[:5]


def generate(root, plan, previous=None, now=None):
    now = now or datetime.now(ZoneInfo('Asia/Shanghai')).isoformat(timespec='seconds')
    ev = Evidence(root)
    stage4 = ev.read({'path': 'docs/baseline/stage4-preparation.json'}, '2026-11-06', '当前隔离原型与门槛状态')
    context = ev.read(plan['contextSource'], stage4['date'], '人工对照01与实际执行记录维护的当前事实')
    baseline_ok = production_hash(root) == plan['productionSnapshot']['sha256']
    modules = []
    for spec in plan['modules']:
        module = {k: v for k, v in spec.items() if k != 'acceptanceItems'}
        module['acceptanceItems'] = []
        for item in spec['acceptanceItems']:
            output = {k: v for k, v in item.items() if k not in ('observation', 'checks', 'reportedStatus', 'gate', 'source', 'controlledE2e')}
            per = {}
            for arch in item['architectures']:
                if item.get('controlledE2e'):
                    state, refs, date, note = controlled_e2e(ev,stage4,arch)
                elif 'gate' in item:
                    state, refs, date, note = gate(ev, stage4, item['gate'], arch)
                elif 'observation' in item:
                    state, refs, date, note = observation(plan, ev, item['observation'], arch, item.get('checks'), baseline_ok)
                else:
                    state, refs, date, note = item['reportedStatus'], [item['source']], None, '目标/实际验收尚未完整确认' if item['reportedStatus'] == 'UNKNOWN' else '未执行此项验收'
                per[arch] = {'status': state, 'scope': item['scope'], 'source': refs, 'observedAt': date, 'historical': date is not None, 'note': note}
            output['perArchitecture'] = per
            output['status'] = aggregate([p['status'] for p in per.values()])
            output['evidencePaths'] = sorted({r['path'] for p in per.values() for r in p['source']})
            output['observedAt'] = max((p['observedAt'] for p in per.values() if p['observedAt']), default=None)
            output['verifiedAt'] = max((p['observedAt'] for p in per.values() if p['observedAt'] and p['status'] in ('PASS','FAIL')), default=None)
            output['note'] = next((p['note'] for p in per.values() if p['note']), None)
            module['acceptanceItems'].append(output)
        module['status'] = aggregate([i['status'] for i in module['acceptanceItems']])
        module['percent'] = spec['estimatedPercent']
        module['percentKind'] = 'ENGINEERING_ESTIMATE'
        module['acceptancePercent'] = accepted_percent(module['acceptanceItems'], spec['acceptancePlanComplete'])
        module['acceptedWeight'] = sum(i['weight'] for i in module['acceptanceItems'] if i['status'] == 'PASS')
        module['plannedWeight'] = sum(i['weight'] for i in module['acceptanceItems'])
        module['contributionPoints'] = round(module['weight'] * module['estimatedPercent'] / 100, 4)
        modules.append(module)
    flat = {i['id']: i for m in modules for i in m['acceptanceItems']}
    critical = [{'id': i['id'], 'name': i['name'], 'status': i['status'], 'perArchitecture': {a: p['status'] for a, p in i['perArchitecture'].items()}, 'source': i['evidencePaths']} for i in flat.values() if i['critical'] and i['status'] != 'PASS']
    blockers = []
    for b in context['blockers']:
        if b.get('status') in ('RESOLVED','PASS'):
            continue
        if b['id'] == 'b-gates' and all(gate(ev,stage4,g,a)[0] == 'PASS' for a in ARCHES for g in plan['coreGateIds']):
            continue
        if b['id'] == 'production-sync-bug' and flat['fs-shared-sync']['status'] == 'PASS':
            continue
        if b['id'] == 'recovery-wiring' and flat['fs-recovery']['status'] == 'PASS':
            continue
        blockers.append(b)
    for b in blockers:
        critical.append({'id': b['id'], 'name': b['problem'], 'status': b['status'], 'source': [b['source']]})
    raw_estimate, percent = estimate(modules, plan['estimation']['displayRoundingStep'], bool(critical))
    accepted = None
    if plan['acceptancePlanComplete'] and all(m['acceptancePlanComplete'] for m in modules):
        accepted = round(sum(m['weight'] * m['acceptancePercent'] / 100 for m in modules), 4)
        if critical and accepted == 100:
            accepted = 99
    def metric(id, name, value, target, unit, status, scope, per, source, date, **extra):
        return {'id': id, 'name': name, 'value': value, 'target': target, 'unit': unit, 'status': status, 'scope': scope, 'perArchitecture': per, 'source': source, 'observedAt': date, 'historical': True, **extra}
    boot = flat['boot-qemu']
    architecture_values = {a: {'value': 1 if p['status'] == 'PASS' else None, 'target': 1, 'status': p['status'], 'scope': 'QEMU单核用户态启动各3次；实板/SMP/参赛版完整验收未覆盖'} for a,p in boot['perArchitecture'].items()}
    architecture_passes = sum(p['status'] == 'PASS' for p in boot['perArchitecture'].values())
    metrics = [metric('architectures', '双架构验收', architecture_passes if any(p['status'] in ('PASS','FAIL') for p in boot['perArchitecture'].values()) else None, 2, '架构', boot['status'], '历史QEMU单核用户态启动达标架构数；不是正式参赛完整达标架构数', architecture_values, boot['evidencePaths'], boot['verifiedAt'], fullTargetAcceptanceStatus='UNKNOWN')]
    metrics.append(metric('syscalls', '系统调用语义验收', None, None, '独立syscall接口', 'UNKNOWN', '目标接口及完整语义合同未冻结；60行能力矩阵含多接口/重复检查，23/22行运行PASS不能换算成独立syscall完成数', {a:{'value':None,'target':None,'status':'UNKNOWN'} for a in ARCHES}, ['docs/baseline/stage3-capabilities.csv','docs/baseline/stage3-capabilities-results.json'], '2026-10-27'))
    official = ev.read({'path':'tests/official/status.json'}, None, '正式测例和regional环境')
    metrics.append(metric('official_tests', '正式测例', None, None, '正式测例', 'NOT_RUN' if official['status']=='NOT_RUN' else 'UNKNOWN', '未接入正式runner/镜像；RV64、LA64均未运行，不使用本地QEMU或历史套件替代', {a:{'value':None,'executed':None,'target':None,'status':'NOT_RUN'} for a in ARCHES}, ['tests/official/status.json'], official['as_of'], executed=None))
    workflow_items = []
    for w in plan['workflows']:
        per = {}
        for a in ARCHES:
            state, refs, date, note = observation(plan, ev, 'extended', a, w['checks'], baseline_ok)
            per[a] = {'status':state,'source':refs,'observedAt':date,'note':note}
        workflow_items.append({**w,'status':aggregate([p['status'] for p in per.values()]),'perArchitecture':per})
    workflows_passed = sum(w['status']=='PASS' for w in workflow_items)
    metrics.append(metric('workflows','应用工作流验收',workflows_passed if workflows_passed else None,None,'端到端工作流','UNKNOWN','已有3项固定基础流程可追溯；11/20版完整应用工作流目标未冻结，分母未知', {a:{'value':sum(w['perArchitecture'][a]['status']=='PASS' for w in workflow_items) or None,'target':None,'status':'UNKNOWN'} for a in ARCHES}, ['docs/baseline/stage3-capabilities-results.json'], '2026-10-27', workflows=workflow_items, knownBaselineWorkflowCount=len(workflow_items)))
    core = {}
    for a in ARCHES:
        states = {g:gate(ev,stage4,g,a)[0] for g in plan['coreGateIds']}
        states['integration_e2e'] = flat['fs-controlled-e2e']['perArchitecture'][a]['status']
        count = sum(s=='PASS' for s in states.values())
        core[a] = {'value':count if any(s in ('PASS','FAIL') for s in states.values()) else None,'target':4,'status':aggregate(list(states.values())),'items':states}
    complete_core = sum(all(core[a]['items'][g]=='PASS' for a in ARCHES) for g in [*plan['coreGateIds'],'integration_e2e'])
    metrics.append(metric('core_design','核心设计验收',complete_core if any(p['value'] is not None for p in core.values()) else None,4,'必需项（两架构均通过才计1）',aggregate([p['status'] for p in core.values()]),'G-B1/2/3与整合端到端；宿主模型、编译和模拟后端探针不替代',core,['docs/baseline/stage4-preparation.json'],stage4['date']))
    regression_per = {}
    for a in ARCHES:
        try:
            spec=plan['observations']['extended']; block=ev.read(spec['source'],spec['date'],'固定15项extended回归')
            raw=ev.read({'path':block['evidence']},spec['date'],'extended summary')
            case=next(c for c in raw['cases'] if c['architecture']==a)
            child=ev.read({'path':case['evidence']},spec['date'],'固定15项extended回归')
            checks=child['checks']; state,_,_,_=observation(plan,ev,'extended',a,[c['name'] for c in checks],baseline_ok)
            if state=='UNKNOWN':raise ValueError('stale inputs')
            if len(checks)!=15:raise ValueError('regression suite changed; review the definition')
            passed=sum(c['passed'] is True for c in checks)
            regression_per[a]={'value':passed,'target':15,'executed':len(checks),'failed':len(checks)-passed,'notRun':0,'status':state}
        except (OSError,ValueError,KeyError,StopIteration):
            regression_per[a]={'value':None,'target':15,'executed':None,'failed':None,'notRun':None,'status':'UNKNOWN'}
    have_regression=all(p['value'] is not None for p in regression_per.values())
    totals={k:sum(p[k] for p in regression_per.values()) if have_regression else None for k in ('value','executed','failed','notRun')}
    metrics.append(metric('regression','稳定性与回归',totals.pop('value'),30,'固定guest检查',aggregate([p['status'] for p in regression_per.values()]),'历史extended固定15项/架构，QEMU单核；不混加46个设备窗口/宿主场景/长时压力，未构成参赛版完整回归',regression_per,['docs/baseline/stage3-capabilities-results.json'],'2026-10-27',**totals,suite='extended-15-checks-per-architecture-20261027'))
    pool=stage4['device_request_pool']
    data={'schemaVersion':1,'project':plan['project'],'updatedAt':now,'timezone':'Asia/Shanghai','targetDate':plan['targetDate'],'targetDateStatus':plan['targetDateStatus'],'targetDateLabel':'原计划日期（非当前承诺）','currentCommittedTargetDate':plan['currentCommittedTargetDate'],'forecastDate':plan['forecastDate'],'forecastReason':plan['forecastReason'],
        'stage':context['stage'],'overall':{'percent':percent,'method':'weighted_engineering_estimate_v1','scope':plan['scope'],'status':'ESTIMATE','label':'工程估算完成度（非验收率）','confidence':plan['estimation']['confidence'],'rangeMeaning':'工程判断区间，不是统计置信区间','estimatedRange':plan['estimation']['range'],'assessedAt':plan['estimation']['reviewedAt'],'rawWeightedPercent':raw_estimate,'displayRoundingStep':plan['estimation']['displayRoundingStep'],'calculation':'sum(module.weight * module.estimatedPercent / 100); round to nearest 5 points; cap below 100 while critical items remain','acceptancePercent':accepted,'acceptanceMethod':'weighted_acceptance_v1','acceptancePlanComplete':plan['acceptancePlanComplete'],'acceptancePlanIncompleteReason':plan['acceptancePlanIncompleteReason'],'criticalOpenItems':critical,'note':plan['estimation']['note']},
        'modules':modules,'metrics':metrics,'nextActions':context['nextActions'],'blockers':blockers,'recentChanges':changes(previous,modules,percent,now),
        'supplementaryMetrics':[{'id':'reserved_device_dma_bytes','name':'设备原型物理预留','value':pool['capacity']['physical_bytes_per_device'],'target':None,'unit':'bytes/device','scope':'A有界私有原型每设备；不是整机峰值','perArchitecture':{a:{'value':pool['capacity']['physical_bytes_per_device']} for a in ARCHES},'observedAt':pool['date'],'source':[pool['evidence']]}, {'id':'pool_request_windows','name':'设备原型零申请请求窗口','value':pool['proof']['zero_allocation_windows'],'target':pool['proof']['zero_allocation_windows'],'unit':'真实I/O测试窗口','scope':'独立原型集合，不加进固定回归或正式测例指标','observedAt':pool['date'],'source':[pool['evidence']]}],
        'sources':list(ev.sources.values()),'generation':{'mode':'READ_EXISTING_RECORDS_ONLY','testsRun':False,'kernelModified':False,'planSource':PLAN,'planSha256':sha(root/PLAN),'generatorSha256':sha(root/'automation/update_dashboard.py'),'productionEvidenceUnchanged':baseline_ok,'rawEvidenceDistribution':'tests/results不随Git分发；缺证据或输入变化重新生成时降为UNKNOWN，不假称本次重跑'}}
    validate(data,plan)
    return data


def validate(data,plan):
    if sum(m['weight'] for m in plan['modules'])!=100:
        raise ValueError('Module weights must sum to 100')
    if [(m['id'],m['weight']) for m in data['modules']]!=[(m['id'],m['weight']) for m in plan['modules']]:
        raise ValueError('Frozen module identities/weights differ from plan')
    if sum(m['weight'] for m in data['modules'])!=100:
        raise ValueError('Published module weights must sum to 100')
    if data['targetDateStatus']!='HISTORICAL_PLAN_NOT_CURRENT_COMMITMENT' or data['targetDate']!=plan['targetDate']:
        raise ValueError('Historical target-date meaning changed')
    if not re.fullmatch(r'S\d+',data['stage']['id']) or not data['stage']['taskId'].startswith(data['stage']['id']+'-'):
        raise ValueError('Stage/task identity mismatch')
    ids=[]
    for module in data['modules']:
        original=next(m for m in plan['modules'] if m['id']==module['id'])
        if module['estimatedPercent']!=original['estimatedPercent'] or module['acceptancePlanComplete']!=original['acceptancePlanComplete']:
            raise ValueError('Module estimate/coverage differs from plan')
        if [(i['id'],i['weight'],i['critical'],i['architectures']) for i in module['acceptanceItems']]!=[(i['id'],i['weight'],i['critical'],i['architectures']) for i in original['acceptanceItems']]:
            raise ValueError('Module acceptance definition differs from fixed plan')
        if sum(i['weight'] for i in module['acceptanceItems'])!=100:
            raise ValueError('Item weights must sum to 100 in '+module['id'])
        if not 0<=module['estimatedPercent']<=100 or module['percent']!=module['estimatedPercent']:
            raise ValueError('Invalid module engineering estimate')
        if module['contributionPoints']!=round(module['weight']*module['estimatedPercent']/100,4):
            raise ValueError('Invalid module contribution')
        for item in module['acceptanceItems']:
            ids.append(item['id'])
            if item['status'] not in ITEM_STATES or item['weight']<=0:
                raise ValueError('Invalid acceptance item')
            if set(item['architectures'])!=set(item['perArchitecture']):
                raise ValueError('Missing per-architecture result')
            if item['status']!=aggregate([p['status'] for p in item['perArchitecture'].values()]):
                raise ValueError('One architecture cannot stand in for another')
            if item['status']=='PASS' and (not item['evidencePaths'] or not item['verifiedAt']):
                raise ValueError('PASS requires evidence and date')
        if module['acceptancePercent']!=accepted_percent(module['acceptanceItems'],module['acceptancePlanComplete']):
            raise ValueError('Invalid module acceptance percent')
    if len(ids)!=len(set(ids)):
        raise ValueError('Duplicate acceptance id')
    raw,displayed=estimate(data['modules'],data['overall']['displayRoundingStep'],bool(data['overall']['criticalOpenItems']))
    if (raw,displayed)!=(data['overall']['rawWeightedPercent'],data['overall']['percent']):
        raise ValueError('Estimate calculation mismatch')
    if data['overall']['method']!='weighted_engineering_estimate_v1' or data['overall']['status']!='ESTIMATE':
        raise ValueError('Engineering estimate must remain labelled')
    if data['overall']['acceptancePlanComplete']!=plan['acceptancePlanComplete']:
        raise ValueError('Published acceptance coverage differs from plan')
    verified=None
    if data['overall']['acceptancePlanComplete'] and all(m['acceptancePlanComplete'] for m in data['modules']):
        verified=round(sum(m['weight']*m['acceptancePercent']/100 for m in data['modules']),4)
        if verified==100 and data['overall']['criticalOpenItems']:
            verified=99
    if data['overall']['acceptancePercent']!=verified:
        raise ValueError('Incomplete plan or incorrect strict acceptance calculation')
    if data['overall']['criticalOpenItems'] and data['overall']['percent']==100:
        raise ValueError('Critical open items forbid 100%')
    if tuple(m['id'] for m in data['metrics'])!=METRIC_IDS:
        raise ValueError('Must retain the six stable metric positions')
    for metric in data['metrics']:
        if not all(k in metric for k in ('value','target','unit','status','scope','perArchitecture','source','observedAt','historical')):
            raise ValueError('Missing metric provenance')
        if metric['status']=='NOT_RUN' and metric['value'] is not None:
            raise ValueError('Unrun metrics must use null, not zero')
    for mid in ('architectures','regression'):
        metric=next(m for m in data['metrics'] if m['id']==mid)
        values=[p['value'] for p in metric['perArchitecture'].values()]
        expected=sum(v for v in values if v is not None) if any(v is not None for v in values) else None
        if mid=='regression' and any(v is None for v in values):
            expected=None
        if metric['value']!=expected:
            raise ValueError('Metric totals disagree with architecture results')
    if data['generation']['testsRun'] or data['generation']['kernelModified']:
        raise ValueError('Dashboard generation cannot execute tests/change kernel')


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--check',action='store_true',help='Validate stored data, not raw-evidence freshness')
    args=parser.parse_args()
    plan=json.loads((ROOT/PLAN).read_text())
    previous=json.loads((ROOT/OUTPUT).read_text()) if (ROOT/OUTPUT).exists() else None
    if args.check:
        if previous is None:parser.error('Missing published status.json')
        validate(previous,plan)
        print('PASS: dashboard schema, weights, estimate, metric and architecture invariants (no tests rerun)')
    else:
        data=generate(ROOT,plan,previous)
        path=ROOT/OUTPUT;path.parent.mkdir(parents=True,exist_ok=True)
        tmp=path.with_suffix('.json.tmp');tmp.write_text(json.dumps(data,ensure_ascii=False,indent=2)+'\n');tmp.replace(path)
        print(f'GENERATED {OUTPUT}: engineering estimate {data["overall"]["percent"]}%; strict acceptance={data["overall"]["acceptancePercent"]}; historical target={data["targetDate"]}')
    return 0


if __name__=='__main__':
    raise SystemExit(main())
