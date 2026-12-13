// Connection-request credentials on every inform, like the stock GenieACS "inform" provision.
// Same credentials as cr_username/cr_password in acs-bench.toml.
const user = "bhacs";
const pass = "bench-cr-pass";
declare("InternetGatewayDevice.ManagementServer.ConnectionRequestUsername", {value: 1}, {value: user});
declare("InternetGatewayDevice.ManagementServer.ConnectionRequestPassword", {value: 1}, {value: pass});
