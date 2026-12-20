use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

use crate::mapfile::{SectorMap, SectorState};
use crate::report::DamageReport;
use crate::scsi::media_id::MediaIdentity;

const SPIRAL_BUCKETS: usize = 2048;

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Generates a standalone dark-retro HTML report featuring an interactive
/// circular CD/DVD platter spiral map and filterable file health table.
#[allow(clippy::too_many_arguments)]
pub fn write_html_report(
    html_path: &Path,
    image_path: &Path,
    map: &SectorMap,
    disc_summary: &str,
    media_id: Option<&MediaIdentity>,
    fingerprint: &str,
    damage: Option<&DamageReport>,
    sha256: Option<&str>,
) -> io::Result<()> {
    let st = map.stats();
    let buckets = map.heatmap(SPIRAL_BUCKETS);
    let mut states_str = String::with_capacity(buckets.len());
    for b in &buckets {
        let code = match b.dominant {
            SectorState::Finished => 'G',
            SectorState::Untried => 'U',
            SectorState::NonTrimmed => 'T',
            SectorState::NonScraped => 'S',
            SectorState::Bad => 'B',
        };
        states_str.push(code);
    }

    let media_html = if let Some(m) = media_id {
        format!(
            "<div class='card'><div class='k'>MEDIA ID</div><div class='v'>{}</div><div class='sub'>{} · {}</div></div>",
            esc(&m.code),
            esc(&m.manufacturer),
            esc(m.risk.label())
        )
    } else {
        "<div class='card'><div class='k'>MEDIA ID</div><div class='v'>—</div><div class='sub'>Ikke aflæst</div></div>".into()
    };

    let mut rows_html = String::new();
    let mut file_ranges_js = String::from("[");
    if let Some(dmg) = damage {
        for fh in &dmg.files {
            let cat = match fh.file.category {
                crate::fs_probe::FileCategory::Photo => "FOTO",
                crate::fs_probe::FileCategory::Video => "VID",
                crate::fs_probe::FileCategory::Encrypted => "KRYP",
                crate::fs_probe::FileCategory::Archive => "ARK",
                crate::fs_probe::FileCategory::Audio => "MUS",
                crate::fs_probe::FileCategory::Other => "FIL",
            };
            let cls = if fh.is_damaged() { "bad" } else { "ok" };
            rows_html.push_str(&format!(
                "<tr class='{cls}' data-cat='{cat}' data-dmg='{}'><td>{cat}</td><td>{:.2}%</td><td>{}</td><td>{}</td></tr>\n",
                u8::from(fh.is_damaged()),
                fh.health_pct,
                fh.missing_sectors,
                esc(&fh.file.path)
            ));
            if let Some(&(s, c)) = fh.file.extents.first() {
                let p_esc = esc(&fh.file.path).replace('\'', "\\'");
                file_ranges_js.push_str(&format!("[{s},{},'{p_esc}'],", s + c));
            }
        }
    }
    file_ranges_js.push(']');

    let html = format!(
        r#"<!doctype html>
<html lang="da">
<head>
<meta charset="utf-8">
<title>DiscReaper Rapport — {img_name}</title>
<style>
  body {{ background:#0b0f0c; color:#b8ffbe; font-family:Consolas,monospace; margin:0; padding:24px; }}
  h1 {{ color:#4eff68; margin:0 0 6px; letter-spacing:1px; }}
  .subhead {{ color:#6ea973; font-size:13px; margin-bottom:18px; }}
  .grid {{ display:grid; grid-template-columns:repeat(auto-fit,minmax(210px,1fr)); gap:12px; margin-bottom:20px; }}
  .card {{ background:#111913; border:1px solid #2b5e34; padding:12px; }}
  .k {{ color:#6ea973; font-size:11px; letter-spacing:1px; }}
  .v {{ font-size:20px; font-weight:bold; color:#e6ffe8; margin:4px 0; word-break:break-all; }}
  .sub {{ font-size:12px; color:#8fd196; }}
  .platter-wrap {{ display:flex; flex-wrap:wrap; gap:24px; align-items:center; background:#111913; border:1px solid #2b5e34; padding:16px; margin-bottom:20px; }}
  #tip {{ background:#071009; border:1px solid #4eff68; padding:10px; min-width:260px; font-size:13px; }}
  .controls button {{ background:#142417; color:#b8ffbe; border:1px solid #2b5e34; padding:6px 10px; margin-right:6px; cursor:pointer; font-family:inherit; }}
  .controls button:hover {{ background:#1f3d24; }}
  .controls input {{ background:#071009; color:#b8ffbe; border:1px solid #2b5e34; padding:6px 10px; font-family:inherit; width:240px; }}
  table {{ width:100%; border-collapse:collapse; margin-top:12px; font-size:13px; }}
  th,td {{ border-bottom:1px solid #1e3b23; padding:6px 8px; text-align:left; }}
  tr.bad td {{ color:#ff7b7b; }}
  tr.ok td {{ color:#7cff8f; }}
</style>
</head>
<body>
<h1>DISCREAPER // OPTISK RETTINGS-RAPPORT</h1>
<div class="subhead">{disc} · Fingerprint: {fp} · SHA-256: {sha}</div>
<div class="grid">
  <div class="card"><div class="k">REDDET</div><div class="v">{pct:.3}%</div><div class="sub">{good} / {total} sektorer</div></div>
  <div class="card"><div class="k">DÅRLIGE / MANGLENDE</div><div class="v">{bad}</div><div class="sub">Uprøvet:{unt} · Trim:{trim} · Scrape:{scr}</div></div>
  {media_html}
</div>
<div class="platter-wrap">
  <canvas id="disc" width="380" height="380"></canvas>
  <div>
    <div style="margin-bottom:10px">■ <span style="color:#38e858">God</span> &nbsp; ■ <span style="color:#f5c542">Trim</span> &nbsp; ■ <span style="color:#ff8c00">Scrape</span> &nbsp; ■ <span style="color:#ff3d3d">Dårlig</span> &nbsp; ■ <span style="color:#445047">Uprøvet</span></div>
    <div id="tip">Hold musen over skiven for at inspicere LBA og fil...</div>
  </div>
</div>
<div class="controls">
  <button onclick="filt('ALL')">Alle</button>
  <button onclick="filt('DMG')">Beskadigede</button>
  <button onclick="filt('FOTO')">Foto</button>
  <button onclick="filt('VID')">Video</button>
  <button onclick="filt('KRYP')">Kryp</button>
  <button onclick="filt('ARK')">Arkiv</button>
  <button onclick="filt('MUS')">Musik</button>
  <input id="q" placeholder="Søg filnavn..." oninput="applyFilter()">
</div>
<table id="tbl"><thead><tr><th>Type</th><th>Sundhed</th><th>Mangler (sek)</th><th>Sti</th></tr></thead><tbody>
{rows_html}
</tbody></table>
<script>
const STATES = "{states_str}";
const TOTAL = {total};
const FILES = {file_ranges_js};
const COL = {{ G:'#38e858', U:'#3c463e', T:'#f5c542', S:'#ff8c00', B:'#ff3d3d' }};
const cv = document.getElementById('disc'), ctx = cv.getContext('2d');
const cx = 190, cy = 190, rIn = 46, rOut = 180;
const n = STATES.length;
ctx.fillStyle = '#070a08'; ctx.fillRect(0,0,380,380);
for (let i=0;i<n;i++) {{
  const t0 = i/n, t1 = (i+1)/n;
  const r0 = Math.sqrt(rIn*rIn + (rOut*rOut - rIn*rIn)*t0);
  const r1 = Math.sqrt(rIn*rIn + (rOut*rOut - rIn*rIn)*t1);
  const a0 = i*0.24, a1 = a0 + 0.28;
  ctx.beginPath(); ctx.arc(cx,cy,(r0+r1)/2,a0,a1);
  ctx.strokeStyle = COL[STATES[i]] || '#444'; ctx.lineWidth = Math.max(2, (r1-r0)*1.9); ctx.stroke();
}}
ctx.beginPath(); ctx.arc(cx,cy,rIn-2,0,Math.PI*2); ctx.fillStyle='#18221a'; ctx.fill();
ctx.beginPath(); ctx.arc(cx,cy,18,0,Math.PI*2); ctx.fillStyle='#070a08'; ctx.fill();
cv.onmousemove = (e) => {{
  const r = cv.getBoundingClientRect();
  const dx = e.clientX - r.left - cx, dy = e.clientY - r.top - cy;
  const d = Math.hypot(dx,dy);
  if (d < rIn || d > rOut) return;
  const frac = (d*d - rIn*rIn) / (rOut*rOut - rIn*rIn);
  const lba = Math.floor(frac * TOTAL);
  const idx = Math.min(n-1, Math.floor(frac * n));
  let hit = FILES.find(f => lba >= f[0] && lba < f[1]);
  document.getElementById('tip').innerHTML =
    'LBA: <b>'+lba+'</b> ('+(frac*100).toFixed(1)+'%)<br>Status: <b>'+STATES[idx]+'</b><br>Fil: '+(hit?hit[2]:'—');
}};
let curMode='ALL';
function filt(m){{ curMode=m; applyFilter(); }}
function applyFilter(){{
  const q=document.getElementById('q').value.toLowerCase();
  for (const tr of document.querySelectorAll('#tbl tbody tr')){{
    const cat=tr.dataset.cat, dmg=tr.dataset.dmg==='1', txt=tr.textContent.toLowerCase();
    const ok=(curMode==='ALL')||(curMode==='DMG'&&dmg)||(curMode===cat);
    tr.style.display=(ok&&txt.includes(q))?'':'none';
  }}
}}
</script>
</body>
</html>"#,
        img_name = esc(&image_path.to_string_lossy()),
        disc = esc(disc_summary),
        fp = esc(fingerprint),
        sha = esc(sha256.unwrap_or("—")),
        pct = st.recovered_pct(),
        good = st.finished,
        total = st.total,
        bad = st.bad,
        unt = st.untried,
        trim = st.non_trimmed,
        scr = st.non_scraped,
        media_html = media_html,
        rows_html = rows_html,
        states_str = states_str,
        file_ranges_js = file_ranges_js,
    );

    if let Some(parent) = html_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let mut f = File::create(html_path)?;
    f.write_all(html.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_probe::{ContentScan, DiscFile, FileCategory};
    use crate::report::evaluate_damage;

    #[test]
    fn writes_html_report_with_escaped_names_and_canvas() {
        let dir = std::env::temp_dir().join("discreaper_html_test");
        let _ = fs::create_dir_all(&dir);
        let p = dir.join("out.report.html");

        let mut map = SectorMap::new(100, 2048);
        map.set_range(0, 90, SectorState::Finished);
        map.set_range(90, 10, SectorState::Bad);
        let scan = ContentScan {
            files: vec![DiscFile {
                path: "DCIM/A<B>&C.JPG".into(),
                size_bytes: 4096,
                extents: vec![(90, 2)],
                category: FileCategory::Photo,
                timestamp: None,
            }],
            photo_count: 1,
            ..Default::default()
        };
        let dmg = evaluate_damage(scan, &map);

        write_html_report(
            &p,
            Path::new("ferie.iso"),
            &map,
            "MOCK DRIVE",
            None,
            "abcd1234",
            Some(&dmg),
            None,
        )
        .unwrap();

        let text = fs::read_to_string(&p).unwrap();
        assert!(text.contains("<canvas id=\"disc\""));
        assert!(text.contains("A&lt;B&gt;&amp;C.JPG"));
        assert!(!text.contains("A<B>&C.JPG"));
        let _ = fs::remove_dir_all(&dir);
    }
}
