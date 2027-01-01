// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

use base64::Engine as _;
use serde_json::{json, Value};

use super::*;

fn run(objects: &[Value]) -> Report {
    let yaml: Vec<String> = objects.iter().map(Value::to_string).collect();
    lint(&yaml.join("\n---\n"), &PlanOptions::default()).unwrap()
}

fn rules(report: &Report) -> Vec<Rule> {
    let mut out: Vec<Rule> = report.findings.iter().map(|f| f.rule).collect();
    out.dedup();
    out
}

fn vm(volumes: Value) -> Value {
    json!({
        "apiVersion": "kubevirt.io/v1", "kind": "VirtualMachine",
        "metadata": {"name": "db", "namespace": "shop"},
        "spec": {"runStrategy": "Always", "template": {"spec": {
            "domain": {"cpu": {"cores": 2}, "memory": {"guest": "2Gi"}, "devices": {}},
            "volumes": volumes
        }}}
    })
}

fn with_data(user_data: &str) -> Report {
    run(&[vm(
        json!([{"name": "init", "cloudInitNoCloud": {"userData": user_data}}]),
    )])
}

fn base64(text: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(text)
}

const KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl a@b";

#[test]
fn a_careful_machine_has_no_findings() {
    let data = format!(
        "#cloud-config\nssh_pwauth: false\nchpasswd: {{expire: false}}\n\
         users:\n  - name: ops\n    lock_passwd: true\n    ssh_authorized_keys:\n      - {KEY}\n\
         ca_certs:\n  trusted:\n    - |\n      -----BEGIN CERTIFICATE-----\n      \
         MIIBszCCAVmgAwIBAgIUQ2x5aGVsbG8xMjM0NTY3ODkwYWJjZGVm\n      -----END CERTIFICATE-----\n\
         runcmd:\n  - echo '{KEY}' >> /root/.ssh/authorized_keys\n  - export TOKEN=$FETCHED\n"
    );
    assert_eq!(with_data(&data).findings, []);
    let referenced = vm(json!([
        {"name": "root", "dataVolume": {"name": "root"}},
        {"name": "init", "cloudInitNoCloud": {"secretRef": {"name": "elsewhere"}}}
    ]));
    let report = run(&[referenced]);
    assert_eq!(report.findings, []);
    assert_eq!(report.machines, 1);
}

#[test]
fn passwords_and_password_login_are_found_and_never_shown() {
    for data in [
        "password: hunter2xyz\nssh_pwauth: true\n",
        "ssh_pwauth: 'yes'\nusers:\n  - name: a\n    passwd: $6$hunter2xyz\n",
        "ssh_pwauth: true\nchpasswd:\n  list: |\n    root:hunter2xyz\n",
        "ssh_pwauth: true\nchpasswd:\n  users:\n    - {name: a, password: hunter2xyz}\n",
        "runcmd:\n  - echo root:hunter2xyz | chpasswd\n  - [sh, -c, 'echo PasswordAuthentication yes']\n",
    ] {
        let report = with_data(&format!("#cloud-config\n{data}"));
        assert_eq!(
            rules(&report),
            [Rule::Password, Rule::SshPasswordAuth],
            "{data}"
        );
        assert!(!format!("{report:?}").contains("hunter2"), "{data}");
    }
    let random = "#cloud-config\nchpasswd:\n  list: |\n    root:RANDOM\n";
    assert_eq!(with_data(random).findings, []);
}

#[test]
fn credentials_and_keys_are_found_in_every_form() {
    let private = "-----BEGIN OPENSSH PRIVATE KEY-----\nhunter2\n-----END OPENSSH PRIVATE KEY-----";
    let script = "#!/bin/sh\nexport API_TOKEN=hunter2xyz\n";
    for (data, rule) in [
        (
            format!(
                "#cloud-config\nssh_keys:\n  rsa_private: |\n    {}\n",
                private.replace('\n', "\n    ")
            ),
            Rule::PrivateKey,
        ),
        (
            "#cloud-config\nubuntu_advantage: {token: hunter2xyz}\n".into(),
            Rule::Credential,
        ),
        (
            format!(
                "#cloud-config\nwrite_files:\n  - path: /x\n    encoding: b64\n    content: {}\n",
                base64(script)
            ),
            Rule::Credential,
        ),
        (script.to_string(), Rule::Credential),
    ] {
        let report = with_data(&data);
        assert_eq!(rules(&report), [rule], "{data}");
        assert!(!format!("{report:?}").contains("hunter2"), "{data}");
    }
    let encoded = vm(json!([{"name": "init", "cloudInitConfigDrive": {
        "userDataBase64": base64("#cloud-config\npassword: hunter2xyz\n"),
        "networkData": "version: 2\nwifis: {w: {access-points: {x: {password: hunter2xyz}}}}\n"
    }}]));
    let report = run(&[encoded]);
    assert_eq!(rules(&report), [Rule::Password]);
    assert_eq!(report.findings.len(), 2);
}

#[test]
fn data_that_cannot_be_used_or_checked_is_said() {
    assert_eq!(rules(&with_data("packages: [vim]\n")), [Rule::Ignored]);
    let bad = with_data("#cloud-config\na: [hunter2\n");
    assert_eq!(rules(&bad), [Rule::Unreadable]);
    assert!(!format!("{bad:?}").contains("hunter2"));
    let packed = vm(json!([{"name": "init", "cloudInitNoCloud": {"userDataBase64": "H4sIAP//"}}]));
    assert_eq!(rules(&run(&[packed])), [Rule::Unreadable]);
}

#[test]
fn secrets_in_the_commit_are_read() {
    let secret = |name: &str, field: &str, value: String| {
        json!({"apiVersion": "v1", "kind": "Secret",
            "metadata": {"name": name, "namespace": "shop"}, field: {"userdata": value}})
    };
    let machine = vm(json!([{"name": "init", "cloudInitNoCloud": {"secretRef": {"name": "a"}}}]));
    let data = "#cloud-config\npassword: hunter2xyz\n";
    let report = run(&[
        machine,
        secret("a", "data", base64(data)),
        // No machine names it, but it says what it is.
        secret("b", "stringData", data.into()),
        // Nor this one, which is some other program's.
        secret("c", "stringData", "password: hunter2xyz".into()),
    ]);
    let found: Vec<&str> = report.findings.iter().map(|f| f.object.as_str()).collect();
    assert_eq!(found, ["Secret/shop/a", "Secret/shop/b"]);
    assert!(!format!("{report:?}").contains("hunter2"));
}

#[test]
fn run_settings_sizes_and_disks_are_checked() {
    let mut bad = vm(json!([
        {"name": "root", "containerDisk": {"image": "x"}},
        {"name": "drivers", "containerDisk": {"image": "y"}}
    ]));
    bad["spec"]["running"] = json!(true);
    bad["spec"]["runStrategy"] = json!("Sometimes");
    bad["spec"]["template"]["spec"]["domain"] =
        json!({"devices": {"disks": [{"name": "drivers", "cdrom": {}}]}});
    let report = run(std::slice::from_ref(&bad));
    assert_eq!(
        rules(&report),
        [
            Rule::RunConflict,
            Rule::RunStrategy,
            Rule::NoMemory,
            Rule::NoCpu,
            Rule::EphemeralDisk
        ]
    );
    assert_eq!(report.findings.len(), 5);

    bad["spec"] = json!({"instancetype": {"name": "u1.small"},
        "template": {"spec": {"domain": {"devices": {}}}}});
    assert_eq!(run(&[bad]).findings, []);
}

#[test]
fn an_instance_may_use_a_container_disk_and_a_pool_may_not() {
    let spec = json!({"domain": {"resources": {"requests": {"memory": "1Gi", "cpu": "1"}}},
        "volumes": [{"name": "root", "containerDisk": {"image": "x"}}]});
    let instance = json!({"apiVersion": "kubevirt.io/v1", "kind": "VirtualMachineInstance",
        "metadata": {"name": "i"}, "spec": spec});
    assert_eq!(run(&[instance]).findings, []);
    let pool = json!({"apiVersion": "pool.kubevirt.io/v1alpha1", "kind": "VirtualMachinePool",
        "metadata": {"name": "p"},
        "spec": {"virtualMachineTemplate": {"spec": {"template": {"spec": spec}}}}});
    assert_eq!(rules(&run(&[pool])), [Rule::EphemeralDisk]);
}
