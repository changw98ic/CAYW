"""CAYW IPC v2 wire reader for the offline Python validation scripts."""
import json
import socket


IPC_VERSION = 2
# The protocol's maximum configurable frame size, before hello advertises the actual limit.
MAX_FRAME_BYTES = 256 * 1024 * 1024


class RpcError(RuntimeError):
    def __init__(self, method, error):
        self.code = error['code']
        super().__init__(f"{method}: {self.code}: {error['message']}")


def encode_frame(frame, limit):
    raw = json.dumps(frame, separators=(',', ':'), allow_nan=False).encode('utf-8')
    if len(raw) > limit:
        raise ValueError('IPC request exceeds advertised frame limit')
    return raw + b'\n'


def unique_fields(pairs):
    fields = {}
    for key, value in pairs:
        if key in fields:
            raise ValueError('duplicate IPC JSON field')
        fields[key] = value
    return fields


def invalid_constant(value):
    raise ValueError(f'invalid IPC JSON constant: {value}')


def decode_json(raw):
    return json.loads(raw.decode('utf-8'), object_pairs_hook=unique_fields,
                      parse_constant=invalid_constant)


def read_frame(reader, limit, record=None):
    raw = reader.readline(limit + 2)
    if not raw:
        raise EOFError('IPC connection ended before response')
    frame = None
    try:
        if len(raw) > limit + 1 or not raw.endswith(b'\n'):
            raise ValueError('truncated or oversized IPC response frame')
        frame = decode_json(raw)
        return frame
    finally:
        if record is not None:
            record(raw, frame)


def response_kind(frame, identity):
    if (not isinstance(frame, dict) or type(frame.get('version')) is not int
            or frame['version'] != IPC_VERSION or frame.get('id') != identity):
        raise ValueError('mismatched IPC response identity or version')
    payload = frame.keys() - {'id', 'version'}
    if payload not in ({'result'}, {'error'}, {'chunk'}):
        raise ValueError('IPC response requires exactly one result, error or chunk')
    if 'error' in payload:
        error = frame['error']
        if (not isinstance(error, dict) or error.keys() != {'code', 'message'}
                or not all(isinstance(value, str) for value in error.values())):
            raise ValueError('malformed IPC error')
    return next(iter(payload))


def read_response(next_frame, identity):
    """Read one terminal envelope; chunk offsets count bytes, not characters."""
    assembled = None
    while True:
        frame = next_frame()
        kind = response_kind(frame, identity)
        if kind != 'chunk':
            if assembled is not None:
                raise ValueError('ordinary IPC response interrupted a chunk stream')
            return frame
        if assembled is None:
            assembled = bytearray()
        chunk = frame['chunk']
        if (not isinstance(chunk, dict) or chunk.keys() != {'offset', 'data', 'done'}
                or type(chunk['offset']) is not int or chunk['offset'] != len(assembled)
                or type(chunk['done']) is not bool or not isinstance(chunk['data'], list)):
            raise ValueError('malformed or out-of-order IPC response chunk')
        if any(type(value) is not int or not 0 <= value <= 255 for value in chunk['data']):
            raise ValueError('IPC response chunk data must be a byte array')
        assembled.extend(chunk['data'])
        if chunk['done']:
            terminal = decode_json(assembled)
            if response_kind(terminal, identity) == 'chunk':
                raise ValueError('nested IPC response chunks')
            return terminal


def result_of(method, response):
    if 'error' in response:
        raise RpcError(method, response['error'])
    return response['result']


def hello_limit(result):
    if (not isinstance(result, dict) or type(result.get('version')) is not int
            or result['version'] != IPC_VERSION
            or type(result.get('max_frame_bytes')) is not int
            or not 256 <= result['max_frame_bytes'] <= MAX_FRAME_BYTES):
        raise ValueError('IPC hello returned an invalid version or frame limit')
    return result['max_frame_bytes']


class Client:
    """One authenticated fixture connection, with one outstanding call at a time."""
    def __init__(self, address, token, *, timeout):
        host, port = address.rsplit(':', 1)
        self.limit = MAX_FRAME_BYTES
        self.sequence = 0
        self.connection = socket.create_connection((host, int(port)), timeout=timeout)
        try:
            self.reader = self.connection.makefile('rb')
            try:
                self.limit = hello_limit(self.request('hello', {'token': token}))
            except BaseException:
                self.reader.close()
                raise
        except BaseException:
            self.connection.close()
            raise

    def request(self, method, params):
        self.sequence += 1
        identity = str(self.sequence)
        frame = {'version': IPC_VERSION, 'id': identity, 'method': method, 'params': params}
        self.connection.sendall(encode_frame(frame, self.limit))
        return result_of(method, read_response(lambda: read_frame(self.reader, self.limit), identity))

    def close(self):
        self.reader.close()
        self.connection.close()

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()
