#!/usr/bin/env python3
"""Generate the public structural schema; Rust remains the semantic authority.
Changes require check_authoring.py conformance fixtures and runtime review.
"""
import argparse
import json
from pathlib import Path


def obj(properties, required=()):
    return dict(type='object', properties=properties, required=list(required), additionalProperties=False)


def arr(items):
    return dict(type='array', items=items)


def nullable(schema):
    return {'anyOf': [schema, {'type': 'null'}]}


def ref(name):
    return {'$ref': '#/$defs/' + name}


def mapping(value):
    return dict(type='object', additionalProperties=value)


def build():
    string = {'type': 'string'}
    boolean = {'type': 'boolean'}
    number = {'type': 'number'}
    u64 = dict(type='integer', minimum=0, maximum=18446744073709551615)
    u32 = dict(type='integer', minimum=0, maximum=4294967295)
    definitions = {}
    definitions['input'] = obj({'type': {'enum': ['string', 'integer', 'decimal', 'boolean', 'list', 'array', 'object']},
                                'default': {}, 'min': nullable(number), 'max': nullable(number),
                                'enum': nullable(arr({})), 'user_only': boolean,
                                'schema': nullable(ref('valueSchema'))}, ['type'])
    definitions['binding'] = obj({k: nullable(string) for k in ['document', 'content', 'hash']})
    definitions['reagent'] = obj({'select': arr(string), 'version': nullable(u32)})
    definitions['requirement'] = obj({'reagent': string, 'action': string, 'on': mapping(string), 'into': mapping({})}, ['reagent', 'action'])
    definitions['mana'] = obj({**{k: nullable(u64) for k in ['requests', 'tokens', 'tool_calls', 'items']}, 'time': nullable(string), 'cost': nullable(string)})
    definitions['drift'] = obj({'on_mismatch': nullable({'enum': ['note', 'warn', 'refuse']})})
    non_null_type = {'enum': ['object', 'array', 'string', 'boolean', 'integer', 'number']}
    single_type = {'enum': ['object', 'array', 'string', 'boolean', 'integer', 'number', 'null']}
    nullable_type = {
        'type': 'array',
        'minItems': 2,
        'maxItems': 2,
        'oneOf': [
            {'prefixItems': [non_null_type, {'const': 'null'}]},
            {'prefixItems': [{'const': 'null'}, non_null_type]},
        ],
    }
    definitions['valueSchema'] = obj({'type': {'anyOf': [single_type, nullable_type]},
        '$defs': mapping(ref('valueSchema')), '$ref': string,
        'enum': {**arr({}), 'minItems': 1}, 'properties': mapping(ref('valueSchema')), 'items': ref('valueSchema'),
        'required': {**arr(string), 'uniqueItems': True}, 'additionalProperties': boolean,
        'minimum': number, 'maximum': number, **{k:u64 for k in ['minLength','maxLength','minItems','maxItems']},
        'title': string, 'description': string, 'default': {}})
    definitions['model'] = obj({'name': nullable(string),
        'one_of': nullable({**arr(string), 'minItems': 1, 'maxItems': 16, 'uniqueItems': True}), 'choose': nullable(string),
        'settings': mapping({}), 'instructions': nullable(string),
        'bind': arr(string), 'prompt': string, 'schema': nullable(ref('valueSchema')), 'abstain_if': nullable(string),
        'images': {'anyOf': [string, {**arr(string), 'maxItems': 8}, {'type': 'null'}]}}, ['prompt'])
    label = dict(type='string', maxLength=64, pattern='^[^\\u0000-\\u001f\\u007f-\\u009f]*$')
    definitions['window'] = obj({'layout': {'enum': ['banner', 'sidebar']}, 'title': label, 'by': label,
        'accent': dict(type='string', pattern='^#[a-fA-F0-9]{6}$'), 'masthead': {**arr(label), 'maxItems': 5}})
    definitions['verify'] = obj({'observe': string, 'arguments': mapping({}), 'expect': mapping({})}, ['observe', 'expect'])
    properties = {'id': nullable(string), 'operation': nullable(string), 'arguments': nullable(mapping({})),
        'verify': nullable(ref('verify')), 'hold': {'type':['boolean','string','null']}, 'unbound': boolean, 'open_target': boolean, 'unwarded_target': boolean, 'petition_ttl': nullable(string), 'forecast': {'type':['object','string','null']}, 'model': nullable(ref('model')), 'ritual': nullable(string),
        'version': nullable(u32), 'hash': nullable(string), 'each': nullable(string), 'steps': nullable(arr(ref('step'))),
        'on_failure': nullable({'enum':['stop','continue']}), 'keep': nullable(arr(string)), 'parallel': nullable({'type':'integer','minimum':1,'maximum':32}),
        'if': nullable(string), 'then': nullable(arr(ref('step'))), 'else': nullable(arr(ref('step'))), 'unknown': nullable(arr(ref('step'))),
        'match': nullable(string), 'cases': nullable(mapping(arr(ref('step')))),
        'fail': nullable(string), 'assert': nullable(string), 'message': nullable(string),
        'retry': nullable(u32), 'fallback': nullable(arr(ref('step')))}
    variants = []
    for kind, fields in [('operation', ['arguments','verify','hold','unbound','open_target','unwarded_target','petition_ttl','forecast','retry','fallback']),
                         ('model', ['retry','fallback']),
                         ('ritual',['arguments','version','hash']),
                         ('each',['steps','on_failure','keep','parallel']),
                         ('if',['then','else','unknown']),
                         ('match',['cases','else']),
                         ('fail', []),
                         ('assert', ['message'])]:
        allowed = {'id', kind, *fields}
        branch = {k: ({'type':'null'} if k not in allowed else v) for k,v in properties.items()}
        branch[kind] = ref('model') if kind == 'model' else string
        required = [kind]
        if kind not in ('if', 'match', 'fail', 'assert'):
            branch['id'] = string
            required.append('id')
        if kind == 'if':
            branch['then'] = arr(ref('step'))
            required.append('then')
        if kind == 'match':
            branch['cases'] = mapping(arr(ref('step')))
            required.append('cases')
        variants.append({'properties':branch, 'required':required})
    definitions['step'] = {**obj(properties), 'oneOf': variants}
    return {'$schema':'https://json-schema.org/draft/2020-12/schema',
        '$id':'urn:summonr:ritual:1',
        'title':'Summonr language version 1 definition',
        'description':'Structural authoring/interchange contract. Rust compilation remains mandatory for references, operations, scopes, bindings, budgets, and pins. This is not the restricted schema dialect used for model outputs.',
        **obj({'language_version': {'const':1, 'default':1}, 'defs': mapping({}), '$defs': mapping({}),
            'ritual':dict(type='string',pattern='^[A-Za-z0-9_-]+$'),
            'description':string, 'window':nullable(ref('window')), 'inputs':mapping(ref('input')), 'bindings':mapping(ref('binding')),
            'model':nullable(string), 'settings':mapping({}), 'reagents':mapping(ref('reagent')),
            'requires':arr(ref('requirement')), 'mana':ref('mana'), 'drift':ref('drift'),
            'output_schema':nullable(ref('valueSchema')), 'steps':arr(ref('step')), 'return':mapping({})}, ['ritual','steps']),
        '$defs':definitions}


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description='Regenerate schemas/ritual-v1.schema.json from Rust contract.')
    parser.parse_args()
    path = Path(__file__).resolve().parents[1] / 'schemas/ritual-v1.schema.json'
    text = json.dumps(build(), indent=2) + '\n'
    path.write_text(text)
    (path.parents[1] / 'book/src/reference/ritual-v1.schema.json').write_text(text)
