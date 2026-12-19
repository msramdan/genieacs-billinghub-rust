//! CWMP SOAP envelope parsing (CPE -> ACS) and building (ACS -> CPE).

use crate::util::xml_escape;
use roxmltree::{Document, Node, ParsingOptions};

pub const DEFAULT_NS: &str = "urn:dslforum-org:cwmp-1-0";

#[derive(Debug, Clone, Default)]
pub struct Inform {
    pub manufacturer: String,
    pub oui: String,
    pub product_class: String,
    pub serial: String,
    pub events: Vec<String>,
    pub retry_count: u32,
    pub params: Vec<(String, String, String)>,
}

#[derive(Debug, Clone)]
pub enum CpeMsg {
    Empty,
    Inform(Inform),
    TransferComplete { command_key: String, fault_code: String, fault_string: String },
    GetRpcMethods,
    GpvResponse(Vec<(String, String, String)>),
    GpnResponse(Vec<(String, bool)>),
    SpvResponse(i32),
    AddObjectResponse { instance: u32 },
    DeleteObjectResponse,
    RebootResponse,
    FactoryResetResponse,
    DownloadResponse(i32),
    Fault { code: String, message: String, detail: String },
    Unknown(String),
}

#[derive(Debug, Clone)]
pub struct Envelope {
    pub id: Option<String>,
    pub ns: String,
    pub msg: CpeMsg,
}

fn text(n: Node) -> String {
    n.children()
        .filter(|c| c.is_text())
        .filter_map(|c| c.text())
        .collect::<String>()
        .trim()
        .to_string()
}

fn child<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.children().find(|c| c.is_element() && c.tag_name().name() == name)
}

fn desc<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.descendants().find(|c| c.is_element() && c.tag_name().name() == name)
}

fn desc_text(n: Node, name: &str) -> String {
    desc(n, name).map(text).unwrap_or_default()
}

fn xsi_type(n: Node) -> String {
    let t = n
        .attributes()
        .find(|a| a.name() == "type")
        .map(|a| a.value().to_string())
        .unwrap_or_else(|| "xsd:string".into());
    if t.contains(':') {
        // normalise any prefix (xs:, xsd:, ns0:) to xsd:
        format!("xsd:{}", t.split(':').next_back().unwrap_or("string"))
    } else {
        format!("xsd:{t}")
    }
}

fn parse_pvs(n: Node) -> Vec<(String, String, String)> {
    n.descendants()
        .filter(|c| c.is_element() && c.tag_name().name() == "ParameterValueStruct")
        .filter_map(|pv| {
            let name = child(pv, "Name").map(text)?;
            let vnode = child(pv, "Value");
            let value = vnode.map(text).unwrap_or_default();
            let typ = vnode.map(xsi_type).unwrap_or_else(|| "xsd:string".into());
            Some((name, value, typ))
        })
        .collect()
}

pub fn parse(body: &str) -> anyhow::Result<Envelope> {
    if body.trim().is_empty() {
        return Ok(Envelope { id: None, ns: DEFAULT_NS.into(), msg: CpeMsg::Empty });
    }
    // Some ONTs put raw control characters (e.g. \u{1} in a LAN host name) into their XML. They are not
    // allowed in XML 1.0 and the parser rejects the whole message; GenieACS accepted it, so drop them.
    let cleaned: String;
    let body = if body.chars().any(|c| (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r')) {
        cleaned = body.chars().filter(|&c| (c as u32) >= 0x20 || matches!(c, '\t' | '\n' | '\r')).collect();
        cleaned.as_str()
    } else {
        body
    };
    let opts = ParsingOptions { allow_dtd: true, ..Default::default() };
    let doc = Document::parse_with_options(body, opts)?;
    let root = doc.root_element();
    let id_node = root.descendants().find(|n| {
        n.is_element()
            && n.tag_name().name() == "ID"
            && n.parent_element().map(|p| p.tag_name().name() == "Header").unwrap_or(false)
    });
    let id = id_node.map(text);
    let body_node = desc(root, "Body").ok_or_else(|| anyhow::anyhow!("no SOAP Body"))?;
    let Some(method) = body_node.children().find(|c| c.is_element()) else {
        return Ok(Envelope { id, ns: DEFAULT_NS.into(), msg: CpeMsg::Empty });
    };
    let ns = method
        .tag_name()
        .namespace()
        .filter(|n| n.contains("cwmp"))
        .or_else(|| id_node.and_then(|n| n.tag_name().namespace()).filter(|n| n.contains("cwmp")))
        .unwrap_or(DEFAULT_NS)
        .to_string();

    let msg = match method.tag_name().name() {
        "Inform" => {
            let did = desc(method, "DeviceId");
            let g = |k: &str| did.map(|d| desc_text(d, k)).unwrap_or_default();
            let events = method
                .descendants()
                .filter(|c| c.is_element() && c.tag_name().name() == "EventCode")
                .map(text)
                .collect();
            CpeMsg::Inform(Inform {
                manufacturer: g("Manufacturer"),
                oui: g("OUI"),
                product_class: g("ProductClass"),
                serial: g("SerialNumber"),
                events,
                retry_count: desc_text(method, "RetryCount").parse().unwrap_or(0),
                params: desc(method, "ParameterList").map(parse_pvs).unwrap_or_default(),
            })
        }
        "GetParameterValuesResponse" => CpeMsg::GpvResponse(parse_pvs(method)),
        "GetParameterNamesResponse" => CpeMsg::GpnResponse(
            method
                .descendants()
                .filter(|c| c.is_element() && c.tag_name().name() == "ParameterInfoStruct")
                .filter_map(|pi| {
                    let name = child(pi, "Name").map(text)?;
                    let w = child(pi, "Writable").map(text).unwrap_or_default();
                    Some((name, w == "1" || w.eq_ignore_ascii_case("true")))
                })
                .collect(),
        ),
        "SetParameterValuesResponse" => CpeMsg::SpvResponse(desc_text(method, "Status").parse().unwrap_or(0)),
        "AddObjectResponse" => CpeMsg::AddObjectResponse {
            instance: desc_text(method, "InstanceNumber").parse().unwrap_or(0),
        },
        "DeleteObjectResponse" => CpeMsg::DeleteObjectResponse,
        "RebootResponse" => CpeMsg::RebootResponse,
        "FactoryResetResponse" => CpeMsg::FactoryResetResponse,
        "DownloadResponse" => CpeMsg::DownloadResponse(desc_text(method, "Status").parse().unwrap_or(0)),
        "TransferComplete" => {
            let fs = desc(method, "FaultStruct");
            CpeMsg::TransferComplete {
                command_key: desc_text(method, "CommandKey"),
                fault_code: fs.map(|f| desc_text(f, "FaultCode")).unwrap_or_default(),
                fault_string: fs.map(|f| desc_text(f, "FaultString")).unwrap_or_default(),
            }
        }
        "GetRPCMethods" => CpeMsg::GetRpcMethods,
        "Fault" => {
            // SOAP Fault -> detail -> cwmp:Fault
            let cwmp_fault = method
                .descendants()
                .find(|c| c.is_element() && c.tag_name().name() == "Fault" && *c != method)
                .unwrap_or(method);
            let detail = cwmp_fault
                .descendants()
                .filter(|c| c.is_element() && c.tag_name().name() == "SetParameterValuesFault")
                .map(|f| format!("{}: {} {}", desc_text(f, "ParameterName"), desc_text(f, "FaultCode"), desc_text(f, "FaultString")))
                .collect::<Vec<_>>()
                .join("; ");
            CpeMsg::Fault {
                code: desc_text(cwmp_fault, "FaultCode"),
                message: desc_text(cwmp_fault, "FaultString"),
                detail,
            }
        }
        other => CpeMsg::Unknown(other.to_string()),
    };
    Ok(Envelope { id, ns, msg })
}

// ---------------------------------------------------------------- builders

pub fn envelope(ns: &str, id: &str, body: &str) -> String {
    format!(
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<soap-env:Envelope xmlns:soap-enc="http://schemas.xmlsoap.org/soap/encoding/" "#,
            r#"xmlns:soap-env="http://schemas.xmlsoap.org/soap/envelope/" "#,
            r#"xmlns:xsd="http://www.w3.org/2001/XMLSchema" "#,
            r#"xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xmlns:cwmp="{ns}">"#,
            r#"<soap-env:Header><cwmp:ID soap-env:mustUnderstand="1">{id}</cwmp:ID></soap-env:Header>"#,
            r#"<soap-env:Body>{body}</soap-env:Body></soap-env:Envelope>"#
        ),
        ns = ns,
        id = xml_escape(id),
        body = body
    )
}

pub fn inform_response() -> String {
    "<cwmp:InformResponse><MaxEnvelopes>1</MaxEnvelopes></cwmp:InformResponse>".into()
}

pub fn transfer_complete_response() -> String {
    "<cwmp:TransferCompleteResponse></cwmp:TransferCompleteResponse>".into()
}

pub fn get_rpc_methods_response() -> String {
    let m = ["Inform", "GetRPCMethods", "TransferComplete"];
    let items: String = m.iter().map(|x| format!("<string>{x}</string>")).collect();
    format!(
        r#"<cwmp:GetRPCMethodsResponse><MethodList soap-enc:arrayType="xsd:string[{}]">{items}</MethodList></cwmp:GetRPCMethodsResponse>"#,
        m.len()
    )
}

pub fn gpv(names: &[String]) -> String {
    let items: String = names.iter().map(|n| format!("<string>{}</string>", xml_escape(n))).collect();
    format!(
        r#"<cwmp:GetParameterValues><ParameterNames soap-enc:arrayType="xsd:string[{}]">{items}</ParameterNames></cwmp:GetParameterValues>"#,
        names.len()
    )
}

pub fn gpn(path: &str, next_level: bool) -> String {
    format!(
        "<cwmp:GetParameterNames><ParameterPath>{}</ParameterPath><NextLevel>{}</NextLevel></cwmp:GetParameterNames>",
        xml_escape(path),
        if next_level { "true" } else { "false" }
    )
}

pub fn spv(values: &[(String, String, String)], key: &str) -> String {
    let items: String = values
        .iter()
        .map(|(n, v, t)| {
            format!(
                r#"<ParameterValueStruct><Name>{}</Name><Value xsi:type="{}">{}</Value></ParameterValueStruct>"#,
                xml_escape(n),
                xml_escape(t),
                xml_escape(v)
            )
        })
        .collect();
    format!(
        r#"<cwmp:SetParameterValues><ParameterList soap-enc:arrayType="cwmp:ParameterValueStruct[{}]">{items}</ParameterList><ParameterKey>{}</ParameterKey></cwmp:SetParameterValues>"#,
        values.len(),
        xml_escape(key)
    )
}

pub fn add_object(name: &str, key: &str) -> String {
    format!(
        "<cwmp:AddObject><ObjectName>{}</ObjectName><ParameterKey>{}</ParameterKey></cwmp:AddObject>",
        xml_escape(name),
        xml_escape(key)
    )
}

pub fn delete_object(name: &str, key: &str) -> String {
    format!(
        "<cwmp:DeleteObject><ObjectName>{}</ObjectName><ParameterKey>{}</ParameterKey></cwmp:DeleteObject>",
        xml_escape(name),
        xml_escape(key)
    )
}

pub fn reboot(key: &str) -> String {
    format!("<cwmp:Reboot><CommandKey>{}</CommandKey></cwmp:Reboot>", xml_escape(key))
}

pub fn factory_reset() -> String {
    "<cwmp:FactoryReset></cwmp:FactoryReset>".into()
}

pub fn download(key: &str, file_type: &str, url: &str, size: u64, target: &str) -> String {
    format!(
        concat!(
            "<cwmp:Download><CommandKey>{}</CommandKey><FileType>{}</FileType><URL>{}</URL>",
            "<Username></Username><Password></Password><FileSize>{}</FileSize>",
            "<TargetFileName>{}</TargetFileName><DelaySeconds>0</DelaySeconds>",
            "<SuccessURL></SuccessURL><FailureURL></FailureURL></cwmp:Download>"
        ),
        xml_escape(key),
        xml_escape(file_type),
        xml_escape(url),
        size,
        xml_escape(target)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const INFORM: &str = r#"<?xml version="1.0"?>
<SOAP-ENV:Envelope xmlns:SOAP-ENV="http://schemas.xmlsoap.org/soap/envelope/" xmlns:cwmp="urn:dslforum-org:cwmp-1-0" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xmlns:xsd="http://www.w3.org/2001/XMLSchema">
<SOAP-ENV:Header><cwmp:ID SOAP-ENV:mustUnderstand="1">42</cwmp:ID></SOAP-ENV:Header>
<SOAP-ENV:Body><cwmp:Inform>
<DeviceId><Manufacturer>Huawei</Manufacturer><OUI>00259E</OUI><ProductClass>EG8145V5</ProductClass><SerialNumber>48575443ABCD</SerialNumber></DeviceId>
<Event><EventStruct><EventCode>0 BOOTSTRAP</EventCode><CommandKey></CommandKey></EventStruct><EventStruct><EventCode>1 BOOT</EventCode><CommandKey/></EventStruct></Event>
<MaxEnvelopes>1</MaxEnvelopes><CurrentTime>2026-12-12T10:00:00</CurrentTime><RetryCount>3</RetryCount>
<ParameterList><ParameterValueStruct><Name>InternetGatewayDevice.DeviceInfo.SoftwareVersion</Name><Value xsi:type="xsd:string">V5R020</Value></ParameterValueStruct>
<ParameterValueStruct><Name>InternetGatewayDevice.ManagementServer.ConnectionRequestURL</Name><Value xsi:type="xsd:string">http://10.0.0.5:7547/cr</Value></ParameterValueStruct></ParameterList>
</cwmp:Inform></SOAP-ENV:Body></SOAP-ENV:Envelope>"#;

    #[test]
    fn tolerates_control_characters() {
        let dirty = INFORM.replace("<Manufacturer>", "<Manufacturer>\u{1}");
        let e = parse(&dirty).unwrap();
        let CpeMsg::Inform(i) = e.msg else { panic!() };
        assert_eq!(i.oui, "00259E");
    }

    #[test]
    fn parses_inform() {
        let e = parse(INFORM).unwrap();
        assert_eq!(e.id.as_deref(), Some("42"));
        assert_eq!(e.ns, "urn:dslforum-org:cwmp-1-0");
        let CpeMsg::Inform(i) = e.msg else { panic!() };
        assert_eq!(i.oui, "00259E");
        assert_eq!(i.serial, "48575443ABCD");
        assert_eq!(i.events, vec!["0 BOOTSTRAP", "1 BOOT"]);
        assert_eq!(i.retry_count, 3);
        assert_eq!(i.params.len(), 2);
        assert_eq!(i.params[0].1, "V5R020");
    }

    #[test]
    fn parses_fault() {
        let x = r#"<soap:Envelope xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/" xmlns:cwmp="urn:dslforum-org:cwmp-1-0"><soap:Body><soap:Fault><faultcode>Client</faultcode><faultstring>CWMP fault</faultstring><detail><cwmp:Fault><FaultCode>9005</FaultCode><FaultString>Invalid parameter name</FaultString></cwmp:Fault></detail></soap:Fault></soap:Body></soap:Envelope>"#;
        let e = parse(x).unwrap();
        match e.msg {
            CpeMsg::Fault { code, message, .. } => {
                assert_eq!(code, "9005");
                assert_eq!(message, "Invalid parameter name");
            }
            m => panic!("{m:?}"),
        }
    }

    #[test]
    fn empty_body() {
        assert!(matches!(parse("  ").unwrap().msg, CpeMsg::Empty));
    }

    #[test]
    fn builds_spv_escaped() {
        let x = spv(&[("A.B".into(), "a<b&c".into(), "xsd:string".into())], "k");
        assert!(x.contains("a&lt;b&amp;c"));
        assert!(x.contains("ParameterValueStruct[1]"));
    }
}
