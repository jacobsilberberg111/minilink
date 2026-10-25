use serde::Serialize;
use std::collections::HashMap;

/// Runs on the Mac via `/bin/sh -s`. Uses only tools that ship with macOS and needs no sudo.
/// Prints `key=value` lines that `parse` turns into `Stats`.
pub const SCRIPT: &str = r#"
export LC_ALL=C
IF=$(route -n get default 2>/dev/null | awk '/interface:/{print $2}')
[ -z "$IF" ] && IF=en0
echo "name=$(scutil --get ComputerName 2>/dev/null)"
echo "os=$(sw_vers -productName) $(sw_vers -productVersion)"
echo "build=$(sw_vers -buildVersion)"
echo "model=$(sysctl -n hw.model)"
echo "chip=$(sysctl -n machdep.cpu.brand_string)"
echo "ncpu=$(sysctl -n hw.ncpu)"
echo "memtotal=$(sysctl -n hw.memsize)"
echo "boot=$(sysctl -n kern.boottime | sed -E 's/^[^0-9]*([0-9]+).*$/\1/')"
echo "now=$(date +%s)"
echo "load=$(sysctl -n vm.loadavg | tr -d '{}')"
echo "swap=$(sysctl -n vm.swapusage)"
echo "pagesize=$(vm_stat | head -1 | sed -E 's/.*page size of ([0-9]+).*/\1/')"
vm_stat | sed -n '2,$p' | awk -F: '{k=$1; gsub(/"/,"",k); gsub(/[^A-Za-z]+/,"_",k); v=$2; gsub(/[^0-9]/,"",v); print "vm_" k "=" v}'
echo "disk=$(df -k /System/Volumes/Data 2>/dev/null | awk 'NR==2{print $2, $4}')"
echo "rootdisk=$(df -k / | awk 'NR==2{print $2, $4}')"
echo "iface=$IF"
echo "ip=$(ipconfig getifaddr $IF 2>/dev/null)"
echo "mac=$(ifconfig $IF 2>/dev/null | awk '/ether/{print $2; exit}')"
echo "mac_en0=$(ifconfig en0 2>/dev/null | awk '/ether/{print $2; exit}')"
echo "net=$(netstat -ibn -I $IF 2>/dev/null | awk '/<Link/{print $7, $10; exit}')"
echo "user=$(stat -f%Su /dev/console 2>/dev/null)"
echo "therm=$(pmset -g therm 2>/dev/null | grep -Ei 'speed_limit' | head -1 | tr -d '[:space:]')"
pmset -g 2>/dev/null | awk '$1=="sleep"||$1=="autorestart"||$1=="womp"||$1=="displaysleep"||$1=="disksleep"||$1=="powernap"{print "pm_" $1 "=" $2}'
echo "filevault=$(fdesetup status 2>/dev/null | head -1)"
echo "autologin=$(defaults read /Library/Preferences/com.apple.loginwindow autoLoginUser 2>/dev/null)"
echo "cpu=$(top -l 2 -n 0 -s 1 2>/dev/null | awk '/^CPU usage/{l=$0} END{print l}')"
ps -Aceo pid=,pcpu=,pmem=,comm= -r 2>/dev/null | head -8 | awk '{p=$1; c=$2; m=$3; $1=$2=$3=""; sub(/^ +/,""); print "proc=" p "|" c "|" m "|" $0}'
"#;

#[derive(Debug, Clone, Serialize, Default)]
pub struct Proc {
    pub pid: u32,
    pub cpu: f32,
    pub mem: f32,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Stats {
    pub name: String,
    pub os: String,
    pub build: String,
    pub model: String,
    pub chip: String,
    pub cpu_count: u32,
    pub mem_total: u64,
    pub mem_used: u64,
    pub mem_compressed: u64,
    pub swap_used_mb: f64,
    pub cpu_user: f32,
    pub cpu_sys: f32,
    pub load: [f32; 3],
    pub uptime_secs: u64,
    pub disk_total: u64,
    pub disk_free: u64,
    pub iface: String,
    pub ip: String,
    pub mac: String,
    pub mac_en0: String,
    pub net_rx_bytes: u64,
    pub net_tx_bytes: u64,
    /// Bytes per second, computed against the previous sample.
    pub net_rx_rate: f64,
    pub net_tx_rate: f64,
    pub console_user: String,
    pub cpu_speed_limit: Option<u32>,
    pub pm_sleep: Option<u32>,
    pub pm_displaysleep: Option<u32>,
    pub pm_autorestart: Option<bool>,
    pub pm_womp: Option<bool>,
    pub filevault_on: bool,
    pub autologin_user: String,
    pub top: Vec<Proc>,
    pub sampled_at: u64,
}

fn num<T: std::str::FromStr>(s: Option<&String>) -> Option<T> {
    s.and_then(|v| v.trim().parse().ok())
}

/// "2.36%" -> 2.36
fn pct(s: &str) -> f32 {
    s.trim().trim_end_matches('%').parse().unwrap_or(0.0)
}

pub fn parse(output: &str, prev: Option<&Stats>) -> Stats {
    let mut kv: HashMap<String, String> = HashMap::new();
    let mut top = Vec::new();
    for line in output.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        if k == "proc" {
            let mut parts = v.splitn(4, '|');
            let pid = parts.next().and_then(|p| p.trim().parse().ok()).unwrap_or(0);
            let cpu = parts.next().map(pct).unwrap_or(0.0);
            let mem = parts.next().map(pct).unwrap_or(0.0);
            let name = parts.next().unwrap_or("").trim().to_string();
            if !name.is_empty() {
                top.push(Proc { pid, cpu, mem, name });
            }
        } else {
            kv.insert(k.to_string(), v.trim().to_string());
        }
    }
    let get = |k: &str| kv.get(k).cloned().unwrap_or_default();

    let mut s = Stats {
        name: get("name"),
        os: get("os"),
        build: get("build"),
        model: get("model"),
        chip: get("chip"),
        cpu_count: num(kv.get("ncpu")).unwrap_or(0),
        mem_total: num(kv.get("memtotal")).unwrap_or(0),
        iface: get("iface"),
        ip: get("ip"),
        mac: get("mac"),
        mac_en0: get("mac_en0"),
        console_user: get("user"),
        autologin_user: get("autologin"),
        filevault_on: get("filevault").contains("On"),
        pm_sleep: num(kv.get("pm_sleep")),
        pm_displaysleep: num(kv.get("pm_displaysleep")),
        pm_autorestart: num::<u32>(kv.get("pm_autorestart")).map(|v| v != 0),
        pm_womp: num::<u32>(kv.get("pm_womp")).map(|v| v != 0),
        top,
        ..Default::default()
    };

    if let Some(now) = num::<u64>(kv.get("now")) {
        s.sampled_at = now;
        // A boot time before 2001 means the value was misread; show no uptime rather than decades.
        if let Some(boot) = num::<u64>(kv.get("boot")).filter(|b| *b > 978_307_200 && *b <= now) {
            s.uptime_secs = now - boot;
        }
    }

    let loads: Vec<f32> = get("load").split_whitespace().filter_map(|v| v.parse().ok()).collect();
    for (i, v) in loads.iter().take(3).enumerate() {
        s.load[i] = *v;
    }

    // "total = 2048.00M  used = 1093.50M  free = 954.50M  (encrypted)"
    let swap = get("swap");
    if let Some(idx) = swap.find("used = ") {
        let rest = &swap[idx + 7..];
        let val: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
        s.swap_used_mb = val.parse().unwrap_or(0.0);
    }

    // Memory used the way Activity Monitor counts it: app memory + wired + compressed.
    let page: u64 = num(kv.get("pagesize")).unwrap_or(4096);
    let vm = |k: &str| num::<u64>(kv.get(&format!("vm_{k}"))).unwrap_or(0);
    let anon = vm("Anonymous_pages");
    let app = if anon > 0 { anon.saturating_sub(vm("Pages_purgeable")) } else { vm("Pages_active") };
    let compressed = vm("Pages_occupied_by_compressor");
    s.mem_used = (app + vm("Pages_wired_down") + compressed) * page;
    s.mem_compressed = compressed * page;
    if s.mem_total > 0 {
        s.mem_used = s.mem_used.min(s.mem_total);
    }

    let disk = if get("disk").is_empty() { get("rootdisk") } else { get("disk") };
    let d: Vec<u64> = disk.split_whitespace().filter_map(|v| v.parse().ok()).collect();
    if d.len() == 2 {
        s.disk_total = d[0] * 1024;
        s.disk_free = d[1] * 1024;
    }

    let n: Vec<u64> = get("net").split_whitespace().filter_map(|v| v.parse().ok()).collect();
    if n.len() == 2 {
        s.net_rx_bytes = n[0];
        s.net_tx_bytes = n[1];
    }
    if let Some(p) = prev {
        let dt = s.sampled_at.saturating_sub(p.sampled_at);
        if dt > 0 && p.iface == s.iface && s.net_rx_bytes >= p.net_rx_bytes && s.net_tx_bytes >= p.net_tx_bytes {
            s.net_rx_rate = (s.net_rx_bytes - p.net_rx_bytes) as f64 / dt as f64;
            s.net_tx_rate = (s.net_tx_bytes - p.net_tx_bytes) as f64 / dt as f64;
        }
    }

    // "CPU usage: 3.40% user, 5.10% sys, 91.48% idle"
    let cpu = get("cpu");
    for part in cpu.trim_start_matches("CPU usage:").split(',') {
        let part = part.trim();
        if let Some(v) = part.strip_suffix(" user") {
            s.cpu_user = pct(v);
        } else if let Some(v) = part.strip_suffix(" sys") {
            s.cpu_sys = pct(v);
        }
    }

    // "CPU_Speed_Limit=100"
    s.cpu_speed_limit = get("therm").split('=').nth(1).and_then(|v| v.trim().parse().ok());

    s
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "name=Jacob's Mac mini
os=macOS 15.6
build=24G84
model=Mac16,10
chip=Apple M4
ncpu=10
memtotal=17179869184
boot=1761300000
now=1761386400
load=1.52 1.71 1.80
swap=total = 2048.00M  used = 1093.50M  free = 954.50M  (encrypted)
pagesize=16384
vm_Pages_free=12000
vm_Pages_active=300000
vm_Pages_inactive=290000
vm_Pages_wired_down=120000
vm_Pages_purgeable=5000
vm_Anonymous_pages=310000
vm_Pages_occupied_by_compressor=40000
disk=239362496 120000000
rootdisk=239362496 120000000
iface=en0
ip=192.168.1.42
mac=aa:bb:cc:dd:ee:ff
mac_en0=aa:bb:cc:dd:ee:ff
net=1000000 500000
user=jacob
therm=CPU_Speed_Limit=100
pm_sleep=0
pm_autorestart=1
pm_womp=1
pm_displaysleep=10
filevault=FileVault is Off.
autologin=
cpu=CPU usage: 3.40% user, 5.10% sys, 91.48% idle
proc=123|25.3|1.2|WindowServer
proc=456|10.0|4.5|Google Chrome Helper
";

    #[test]
    fn parses_sample() {
        let s = parse(SAMPLE, None);
        assert_eq!(s.model, "Mac16,10");
        assert_eq!(s.cpu_count, 10);
        assert_eq!(s.uptime_secs, 86400);
        assert_eq!(s.load, [1.52, 1.71, 1.80]);
        assert!((s.swap_used_mb - 1093.5).abs() < 0.01);
        assert_eq!(s.mem_used, (305000 + 120000 + 40000) * 16384);
        assert_eq!(s.disk_free, 120000000 * 1024);
        assert!((s.cpu_user - 3.4).abs() < 0.01);
        assert!((s.cpu_sys - 5.1).abs() < 0.01);
        assert_eq!(s.cpu_speed_limit, Some(100));
        assert_eq!(s.pm_sleep, Some(0));
        assert_eq!(s.pm_autorestart, Some(true));
        assert!(!s.filevault_on);
        assert_eq!(s.top.len(), 2);
        assert_eq!(s.top[1].name, "Google Chrome Helper");

        // Microseconds misread as the boot time must not turn into a 56-year uptime.
        let bad = parse(&SAMPLE.replace("boot=1761300000", "boot=123456"), None);
        assert_eq!(bad.uptime_secs, 0);

        let mut later = SAMPLE.replace("now=1761386400", "now=1761386410");
        later = later.replace("net=1000000 500000", "net=1100000 520000");
        let s2 = parse(&later, Some(&s));
        assert!((s2.net_rx_rate - 10000.0).abs() < 0.1);
        assert!((s2.net_tx_rate - 2000.0).abs() < 0.1);
    }
}
