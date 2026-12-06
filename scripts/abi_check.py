#!/usr/bin/env python3
"""Loads the built plugin through the C ABI the way CLIProxyAPI does and checks every method."""

import ctypes
import json
import sys


class Buffer(ctypes.Structure):
    _fields_ = [("ptr", ctypes.c_void_p), ("len", ctypes.c_size_t)]


CALL = ctypes.CFUNCTYPE(ctypes.c_int, ctypes.c_char_p, ctypes.c_void_p, ctypes.c_size_t, ctypes.POINTER(Buffer))
FREE = ctypes.CFUNCTYPE(None, ctypes.c_void_p, ctypes.c_size_t)
SHUTDOWN = ctypes.CFUNCTYPE(None)


class PluginApi(ctypes.Structure):
    _fields_ = [("abi_version", ctypes.c_uint32), ("call", CALL), ("free_buffer", FREE), ("shutdown", SHUTDOWN)]


def call(api, method, payload=b""):
    out = Buffer()
    raw = ctypes.create_string_buffer(payload, len(payload)) if payload else None
    code = api.call(method, ctypes.cast(raw, ctypes.c_void_p) if raw else None, len(payload), ctypes.byref(out))
    body = json.loads(ctypes.string_at(out.ptr, out.len)) if out.ptr else None
    api.free_buffer(out.ptr, out.len)
    return code, body


def main(path):
    lib = ctypes.CDLL(path)
    lib.cliproxy_plugin_init.argtypes = [ctypes.c_void_p, ctypes.POINTER(PluginApi)]
    api = PluginApi()
    assert lib.cliproxy_plugin_init(None, ctypes.byref(api)) == 0
    assert lib.cliproxy_plugin_init(None, None) == 1
    assert api.abi_version == 1

    for method in (b"plugin.register", b"plugin.reconfigure"):
        code, body = call(api, method)
        assert code == 0 and body["ok"] and body["result"]["capabilities"]["usage_plugin"] is True, body
        assert body["result"]["metadata"]["Name"] == "cliproxy-usage-telemetry", body

    record = json.dumps({"RequestID": "r1", "TraceID": "abcd1234", "Latency": 1500000000}).encode()
    assert call(api, b"usage.handle", record) == (0, {"ok": True, "result": {}})
    assert call(api, b"usage.handle") == (0, {"ok": True, "result": {}})

    code, body = call(api, b"nope")
    assert code == 1 and body["error"]["code"] == "unknown_method", body
    code, body = call(api, None)
    assert code == 1 and body["error"]["code"] == "invalid_method", body
    code, body = call(api, b"\xff\xfe")
    assert code == 1 and body["error"]["code"] == "invalid_method", body

    for _ in range(10000):
        call(api, b"usage.handle", record)
    api.shutdown()
    print("abi check ok")


if __name__ == "__main__":
    main(sys.argv[1])
