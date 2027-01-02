#!/usr/bin/env python3
import json, os, sys
root = os.path.dirname(os.path.abspath(__file__))
if sys.argv[1:] == ['--version']:
    print('1.6.7')
    sys.exit(0)
def record(frame):
    with open(os.path.join(root, 'rpc.log'), 'a') as log:
        log.write(json.dumps(frame) + '\n')
if sys.argv[1:2] == ['--conversation']:
    args = sys.argv[1:]
    session = args[1]
    model = args[args.index('--model') + 1]
    record({'method': 'headless/compact', 'params': {'session': session, 'model': model, 'args':args}})
    assert args[args.index('--print') + 1] == '/compact'
    print(json.dumps({'event':'init','conversation_id':session,'init':{
        'model':model, 'expanded_commands':[{'name':'compact','type':'system'}]}}))
    if not os.path.exists(os.path.join(root, 'omit-checkpoint')):
        print(json.dumps({'event':'step_update','step_update':{
            'conversation_id':'another-session' if os.path.exists(os.path.join(root, 'wrong-checkpoint-session')) else session,
            'step_type':'checkpoint','state':'DONE'}}))
    print(json.dumps({'event':'result','result':{'conversation_id':session,'status':'SUCCESS'}}))
    sys.exit(0)
assert sys.argv[1:] == ['acp']
def send(**frame):
    print(json.dumps({'jsonrpc': '2.0', **frame}), flush=True)
def update(kind, **data):
    send(method='session/update', params={'sessionId': 'native-gemini',
                                          'update': {'sessionUpdate': kind, **data}})
def option(id, active, choices):
    return {'id': id, 'currentValue': active, 'options': [
        {'value': value, 'name': label, **flags} for value, label, flags in choices]}
model = 'gemini-helium' if os.path.exists(os.path.join(root, 'working-default')) else 'unavailable-default'
mode = 'default'
effort = 'low'
app_server = None
def config():
    return {'configOptions': [
        option('model', model, [
            ('unavailable-default', 'Unavailable default', {}),
            ('gemini-helium', 'Gemini Helium', {}),
            ('gemini-hydrogen', 'Gemini Hydrogen', {}),
            ('disabled-model', 'Disabled', {'disabled': True}),
            ('', 'Broken entry', {})]),
        option('thought_level', effort, [(level, level.title(), {}) for level in ('low', 'high')]),
        option('mode', mode, [(kind, kind, {}) for kind in ('default', 'plan')])]}
def say(text):
    update('agent_message_chunk', content={'type': 'text', 'text': text})
for line in sys.stdin:
    frame = json.loads(line)
    record(frame)
    method = frame.get('method')
    params = frame.get('params', {})
    if method == 'session/cancel':
        break
    request_id = frame['id']
    if method == 'initialize':
        result = {'protocolVersion': 1, 'agentCapabilities': {
            'promptCapabilities': {'image': True}, 'mcpCapabilities': {'http': not os.path.exists(os.path.join(root, 'no-http'))},
            'sessionCapabilities': {'resume': {}, 'close': {}},
            '_meta': {'antigravity': {'systemPrompt': {'append': True}}}}}
        if os.path.exists(os.path.join(root, 'session-options')):
            result['agentCapabilities']['sessionCapabilities']['options'] = {}
    elif method == 'session/options':
        assert 'mcpServers' not in params
        result = config()
    elif method in ('session/new', 'session/resume'):
        if os.path.exists(os.path.join(root, 'signed-out')):
            send(id=request_id, error={'code': -32000, 'message': 'Authentication required'})
            continue
        if os.path.exists(os.path.join(root, 'session-options')):
            assert len(params['configOptions']) == 1
            chosen = params['configOptions'][0]
            assert chosen['configId'] == 'model'
            model = chosen['value']
        servers = params.get('mcpServers', [])
        app_server = servers[0]['name'] if servers else None
        result = {'sessionId': 'native-gemini', **config()}
    elif method == 'session/set_config_option':
        choice = params['value']
        if choice == 'unavailable-default' or os.path.exists(os.path.join(root, 'reject-' + choice)):
            send(id=request_id, error={'code': -32602, 'message': 'This model is unavailable'})
            continue
        if params['configId'] == 'model':
            if not os.path.exists(os.path.join(root, 'ignore-selection')):
                model = choice
        elif params['configId'] == 'mode':
            mode = choice
        elif params['configId'] == 'thought_level':
            effort = choice
        result = config()
    elif method == 'session/close':
        result = {}
    elif method == 'session/prompt':
        text = params['prompt'][-1]['text']
        if text in ('permission', 'deny silently', 'unknown app tool', 'external tool', 'known app tool'):
            name = {
                'unknown app tool': f'{app_server}_unrecognized',
                'external tool': 'smaller_talk_chats_read_chat_history',
                'known app tool': f'{app_server}_read_chat_history',
            }.get(text, 'edit')
            send(id='permission', method='session/request_permission',
                 params={'sessionId': 'native-gemini', 'toolCall': {'title': 'Edit fixture', 'name': name},
                         'options': [{'kind': 'allow_always', 'optionId': 'persist-rule'},
                                     {'kind': 'allow_once', 'optionId': 'allow-this-request'},
                                     {'kind': 'reject_once', 'optionId': 'deny-this-request'}]})
            answer = json.loads(sys.stdin.readline())
            record(answer)
            if text != 'deny silently':
                say(answer['result']['outcome']['optionId'])
        elif text == 'cancel':
            say('partial')
            continue
        else:
            assert model in ('gemini-helium', 'gemini-hydrogen'), model
            say('using ')
            say(model)
        result = {'stopReason': 'end_turn'}
    else:
        raise AssertionError(method)
    send(id=request_id, result=result)
