// BillingHub ACS - export data GenieACS untuk migrasi ke ACS Rust (read-only, tidak mengubah apa pun).
//
//   mongosh --quiet genieacs deploy/genieacs-export.js > genieacs-export.ndjson
//   billinghub-acs -c /etc/billinghub-acs/config.toml import-genieacs genieacs-export.ndjson
//
// Satu baris JSON per record: device (parameter + tag) dan user UI (hash password GenieACS).
// VirtualParameters tidak diekspor: ACS Rust menghitungnya sendiri dari parameter.
// Jalan di mongosh 1.x/2.x (Mongo 3.6 - 8).

function ms(d) {
  if (d instanceof Date) return d.getTime();
  if (typeof d === "number") return d;
  return 0;
}

function val(v) {
  if (v === undefined || v === null) return null;
  if (v instanceof Date) return v.toISOString();
  if (typeof v === "object" && v.toString) return v.toString(); // Long, Decimal128, ObjectId
  return v;
}

function walk(node, path, out) {
  for (const k of Object.keys(node)) {
    if (k.charAt(0) === "_") continue;
    const c = node[k];
    if (c === null || typeof c !== "object") continue;
    const p = path + k;
    const w = typeof c._writable === "boolean" ? c._writable : null;
    if (c._object === true || (c._object === undefined && c._value === undefined && Object.keys(c).some((x) => x.charAt(0) !== "_"))) {
      out.push([p + ".", null, "", w, true, ms(c._timestamp)]);
      walk(c, p + ".", out);
    } else {
      out.push([p, val(c._value), c._type || "", w, false, c._value === undefined ? 0 : ms(c._timestamp)]);
    }
  }
}

let n = 0;
db.devices.find().batchSize(50).forEach((d) => {
  const root = d.InternetGatewayDevice ? "InternetGatewayDevice" : d.Device ? "Device" : "InternetGatewayDevice";
  const out = [];
  if (d[root]) {
    out.push([root + ".", null, "", typeof d[root]._writable === "boolean" ? d[root]._writable : null, true, ms(d[root]._timestamp)]);
    walk(d[root], root + ".", out);
  }
  const di = d._deviceId || {};
  let tags = d._tags || [];
  if (!Array.isArray(tags)) tags = Object.keys(tags);
  print(JSON.stringify({
    t: "dev",
    id: String(d._id),
    oui: di._OUI || "",
    pc: di._ProductClass || "",
    sn: di._SerialNumber || "",
    mf: di._Manufacturer || "",
    reg: ms(d._registered),
    inf: ms(d._lastInform),
    boot: ms(d._lastBoot),
    bs: ms(d._lastBootstrap),
    root: root + ".",
    tags: tags,
    p: out,
  }));
  n++;
});

db.users.find().forEach((u) => {
  if (!u.password || !u.salt) return;
  print(JSON.stringify({ t: "user", u: String(u._id), pw: u.password, salt: u.salt, roles: u.roles || "" }));
});

// ringkasan (diabaikan oleh import)
print(JSON.stringify({ t: "end", devices: n }));
