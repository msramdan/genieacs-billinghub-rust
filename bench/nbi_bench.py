#!/usr/bin/env python3
"""Small NBI load tool (stdlib only) used by bench/run.sh against GenieACS and BillingHub ACS alike.

  nbi_bench.py wait   <base>                       wait until NBI answers, print ms
  nbi_bench.py count  <base> [query-json]          number of devices (total header)
  nbi_bench.py ids    <base> <n>                   print n device ids
  nbi_bench.py tasks  <base>                       number of queued tasks
  nbi_bench.py lookup <base> <reqs> <conc>         GET device by serial number
  nbi_bench.py list   <base> <reqs> <conc>         GET 100 devices with projection
  nbi_bench.py summon <base> <reqs> <conc>         POST getParameterValues with connection_request
  nbi_bench.py queue  <base> <conc> <task-json>    POST task (no connection request) to every device
  nbi_bench.py put    <base> <path> <file>         PUT a file's content (GenieACS provision / preset)
Results are printed as one JSON line.
"""
import json, sys, time, random, statistics
import urllib.request, urllib.parse, urllib.error
from concurrent.futures import ThreadPoolExecutor


def req(url, method="GET", body=None, timeout=60):
    data = json.dumps(body).encode() if body is not None else None
    r = urllib.request.Request(url, data=data, method=method)
    if data is not None:
        r.add_header("Content-Type", "application/json")
    t = time.perf_counter()
    try:
        with urllib.request.urlopen(r, timeout=timeout) as resp:
            payload = resp.read()
            return resp.status, (time.perf_counter() - t) * 1000, resp.headers, payload
    except urllib.error.HTTPError as e:
        return e.code, (time.perf_counter() - t) * 1000, e.headers, e.read()
    except Exception as e:  # connection refused / timeout
        return 0, (time.perf_counter() - t) * 1000, {}, str(e).encode()


def q(base, path, **params):
    return base.rstrip("/") + path + ("?" + urllib.parse.urlencode(params) if params else "")


def total(base, path, query=None):
    params = {"limit": "1", "projection": "_id"}
    if query:
        params["query"] = query
    st, _, h, body = req(q(base, path, **params))
    if st == 404 and path.endswith("/"):          # some NBIs only route the collection without a trailing slash
        st, _, h, body = req(q(base, path.rstrip("/"), **params))
    if st != 200:
        return -1
    t = h.get("total") if h else None
    return int(t) if t is not None else len(json.loads(body))


def all_ids(base, n):
    st, _, _, body = req(q(base, "/devices/", projection="_id", limit=str(n)))
    return [d["_id"] for d in json.loads(body)] if st == 200 else []


def run(n, conc, fn):
    lat, codes = [], {}
    t0 = time.perf_counter()
    with ThreadPoolExecutor(conc) as ex:
        for st, ms in ex.map(lambda i: fn(i), range(n)):
            lat.append(ms)
            codes[st] = codes.get(st, 0) + 1
    wall = time.perf_counter() - t0
    lat.sort()
    pct = lambda p: round(lat[min(len(lat) - 1, int(len(lat) * p))], 1)
    return {"requests": n, "concurrency": conc, "wall_s": round(wall, 2), "rps": round(n / wall, 1),
            "p50_ms": pct(0.50), "p95_ms": pct(0.95), "p99_ms": pct(0.99), "max_ms": round(lat[-1], 1),
            "mean_ms": round(statistics.mean(lat), 1), "status": codes}


def main():
    cmd, base = sys.argv[1], sys.argv[2]
    if cmd == "wait":
        t0 = time.perf_counter()
        while req(q(base, "/devices/", limit="1"), timeout=2)[0] != 200:
            time.sleep(0.05)
        print(json.dumps({"ready_ms": round((time.perf_counter() - t0) * 1000)}))
    elif cmd == "put":
        body = open(sys.argv[4], "rb").read()
        r = urllib.request.Request(base.rstrip("/") + sys.argv[3], data=body, method="PUT")
        with urllib.request.urlopen(r, timeout=30) as resp:
            print(json.dumps({"put": sys.argv[3], "status": resp.status}))
    elif cmd == "count":
        print(json.dumps({"devices": total(base, "/devices/", sys.argv[3] if len(sys.argv) > 3 else None)}))
    elif cmd == "tasks":
        print(json.dumps({"tasks": total(base, "/tasks/")}))
    elif cmd == "ids":
        print("\n".join(all_ids(base, int(sys.argv[3]))))
    elif cmd in ("lookup", "list", "summon"):
        n, conc = int(sys.argv[3]), int(sys.argv[4])
        ids = all_ids(base, 100000)
        random.seed(1)
        if cmd == "lookup":
            serials = [i.rsplit("-", 1)[-1] for i in ids]
            fn = lambda i: req(q(base, "/devices/", query=json.dumps({"_deviceId._SerialNumber": random.choice(serials)}),
                                 projection="_id,_lastInform,InternetGatewayDevice.DeviceInfo.SoftwareVersion"))[:2]
        elif cmd == "list":
            proj = "_id,_lastInform,_deviceId,InternetGatewayDevice.DeviceInfo.SoftwareVersion,InternetGatewayDevice.DeviceInfo.UpTime"
            fn = lambda i: req(q(base, "/devices/", projection=proj, limit="100", skip=str((i * 100) % max(1, len(ids)))))[:2]
        else:
            body = {"name": "getParameterValues", "parameterNames": ["InternetGatewayDevice.DeviceInfo.UpTime"]}
            fn = lambda i: req(q(base, "/devices/" + urllib.parse.quote(random.choice(ids), safe="") + "/tasks",
                                 connection_request="", timeout="5000"), "POST", body)[:2]
        print(json.dumps({"test": cmd, "devices": len(ids), **run(n, conc, fn)}))
    elif cmd == "queue":
        conc, task = int(sys.argv[3]), json.loads(sys.argv[4])
        ids = all_ids(base, 100000)
        fn = lambda i: req(q(base, "/devices/" + urllib.parse.quote(ids[i], safe="") + "/tasks"), "POST", task)[:2]
        print(json.dumps({"test": "queue", **run(len(ids), conc, fn)}))


if __name__ == "__main__":
    main()
