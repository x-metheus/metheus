"""Test-only executor. Route operations to the conversation test's scripted replies.

The daemon speaks v1 over inherited stdio. A loopback connection represents one
pending scenario step so Rust tests can hold, complete, or interrupt it at will.
"""
import asyncio
import json
import os
import socket
import sys


def line(value):
    return json.dumps(value, separators=(',', ':')).encode() + b'\n'


def step(request):
    fields = dict(request['operation'], bot=request['bot'], version=request['version'])
    if fields['op'] == 'browser':
        fields.update(fields.pop('action'))
    elif fields['op'] == 'input':
        fields.update(fields.pop('input'))
    elif fields['op'] == 'retain':
        fields['stream'] = True
    return fields


def response(request, fields):
    result = dict(id=request['id'], version=fields.pop('version', 1),
                  bot=fields.pop('bot', request['bot']))
    status = fields.pop('status')
    if status == 'available':
        result['state'] = dict(status=status, revision=fields.pop('revision'), observation=fields)
    else:
        result['state'] = dict(status=status, **fields)
    return line(result)


async def serve(request, channel, frames):
    try:
        reader, writer = await asyncio.open_connection('127.0.0.1', PORT, limit=6 * 1024**2)
    except ConnectionRefusedError:
        channel.close()
        return
    try:
        while True:
            fields = step(request)
            writer.write(line(fields))
            data = await reader.readline()
            if not data:
                channel.write(response(request, dict(status='interrupted', revision=fields['revision'])))
                return
            channel.write(response(request, json.loads(data)))
            if frames is None:
                return
            if fields.get('kind') == 'help':
                await reader.read(1)
                channel.write(response(request, dict(status='released', revision=fields['revision'], lease=fields['lease'])))
                return
            request = await frames.get()
    finally:
        writer.close()


async def main():
    reader, channel = await asyncio.open_connection(sock=socket.socket(fileno=0))
    calls, leases = {}, {}
    while data := await reader.readline():
        if not os.path.exists(sys.argv[1]):
            return
        request = json.loads(data)
        op = request['operation']
        if op['op'] == 'cancel':
            task = calls.get(op['target'])
            if task:
                task.cancel()
        elif op['op'] == 'release':
            task, _ = leases.pop(op['lease'])
            task.cancel()
        elif op['op'] == 'frame':
            leases[op['lease']][1].put_nowait(request)
        else:
            frames = asyncio.Queue() if op['op'] == 'retain' else None
            task = asyncio.create_task(serve(request, channel, frames))
            calls[request['id']] = task
            task.add_done_callback(lambda _, key=request['id']: calls.pop(key, None))
            if frames is not None:
                leases[op['lease']] = (task, frames)


asyncio.run(main())
