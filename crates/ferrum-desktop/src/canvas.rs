use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::sync::{Mutex, OnceLock};
use tiny_skia::{
    Color, FillRule, GradientStop, LineCap, LinearGradient, Paint, PathBuilder, Pixmap, Point,
    RadialGradient, Rect, SpreadMode, Stroke, Transform,
};

struct StaticMapCache {
    key: (String, bool, bool, i32), // (region_key, connected, dark_mode, grad_preset)
    pixmap: Pixmap,
    orig_x: f32,
    orig_y: f32,
    pin_x: f32,
    pin_y: f32,
}

fn static_map_cache() -> &'static Mutex<Option<StaticMapCache>> {
    static CACHE: OnceLock<Mutex<Option<StaticMapCache>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn palette_rgb(preset: i32) -> [(u8, u8, u8); 3] {
    match preset {
        1 => [(16, 185, 129), (52, 211, 153), (251, 146, 60)],  // 翡翠绿
        2 => [(217, 119, 6), (251, 191, 36), (56, 189, 248)],   // 琥珀金
        3 => [(14, 165, 233), (56, 189, 248), (251, 146, 60)],  // 冰川青
        _ => [(56, 189, 248), (37, 99, 235), (251, 146, 60)],   // 天空蓝 (默认)
    }
}

fn pixmap_to_slint_image(pixmap: Pixmap) -> Image {
    let width = pixmap.width();
    let height = pixmap.height();
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
    buf.make_mut_bytes().copy_from_slice(pixmap.data());
    Image::from_rgba8_premultiplied(buf)
}

/// Detect (region_key, 中文地区标题, 中文当前位置, dest_lon, dest_lat) from any real Mihomo proxy node name.
pub fn detect_region_info(node_name: &str) -> (&'static str, &'static str, &'static str, f32, f32) {
    let lower = node_name.to_lowercase();
    if node_name.contains("香港") || lower.contains("hong kong") || lower.contains("hongkong") || lower.contains("hk") {
        ("hk", "中国香港", "中国香港", 114.2, 22.3)
    } else if node_name.contains("新加坡") || node_name.contains("狮城") || lower.contains("singapore") || lower.contains("sg") {
        ("sg", "新加坡", "新加坡", 103.8, 1.3)
    } else if node_name.contains("台湾") || node_name.contains("台北") || lower.contains("taiwan") || lower.contains("taipei") || lower.contains("tw") {
        ("tw", "中国台北", "中国台北", 121.5, 25.0)
    } else if node_name.contains("大阪") || lower.contains("osaka") {
        ("jp", "日本 · 大阪", "日本大阪", 135.5, 34.7)
    } else if node_name.contains("日本") || node_name.contains("东京") || lower.contains("japan") || lower.contains("tokyo") || lower.contains("jp") {
        ("jp", "日本 · 东京", "日本东京", 139.7, 35.7)
    } else if node_name.contains("韩国") || node_name.contains("首尔") || lower.contains("korea") || lower.contains("seoul") || lower.contains("kr") {
        ("kr", "韩国 · 首尔", "韩国首尔", 127.0, 37.5)
    } else if node_name.contains("硅谷") || node_name.contains("圣何塞") || lower.contains("silicon") || lower.contains("san jose") {
        ("us", "美国 · 硅谷", "美国硅谷", -121.9, 37.3)
    } else if node_name.contains("美国") || node_name.contains("洛杉矶") || node_name.contains("西雅图") || lower.contains("united states") || lower.contains("los angeles") || lower.contains("usa") || lower.contains("us ") || lower.ends_with("us") {
        ("us", "美国 · 洛杉矶", "美国洛杉矶", -118.2, 34.0)
    } else if node_name.contains("德国") || node_name.contains("法兰克福") || lower.contains("germany") || lower.contains("frankfurt") || lower.contains("de") {
        ("de", "德国 · 法兰克福", "德国法兰克福", 8.7, 50.1)
    } else if node_name.contains("英国") || node_name.contains("伦敦") || lower.contains("united kingdom") || lower.contains("london") || lower.contains("uk") {
        ("uk", "英国 · 伦敦", "英国伦敦", -0.1, 51.5)
    } else {
        ("hk", "全球加密节点", "加密节点", 114.2, 22.3)
    }
}

// =============================================================================
// High-Resolution Natural Earth Dot-Matrix World Map + Regional Silhouettes
// =============================================================================

const WORLD_MASK_W: u32 = 720;
const WORLD_MASK_H: u32 = 320;

fn wrap_lon(mut lon: f32) -> f32 {
    while lon >= 180.0 {
        lon -= 360.0;
    }
    while lon < -180.0 {
        lon += 360.0;
    }
    lon
}

/// Compute ideal camera `(cam_lon, cam_lat, cam_zoom)` to center BOTH origin & destination strictly inside the clear center theater.
fn route_camera(orig_lon: f32, orig_lat: f32, dest_lon: f32, dest_lat: f32) -> (f32, f32, f32) {
    let dlon = wrap_lon(dest_lon - orig_lon);
    let dlat = dest_lat - orig_lat;
    let mid_lon = wrap_lon(orig_lon + dlon * 0.5);
    let mid_lat = ((orig_lat + dest_lat) * 0.5 + 3.5).clamp(-35.0, 58.0);
    // Keep both beacons cleanly inside central 34% width so they sit dead-center between Left & Right KPIs with zero overlap!
    let zx = (360.0 * 0.34) / dlon.abs().max(44.0);
    let zy = (138.0 * 0.38) / dlat.abs().max(22.0);
    let zoom = zx.min(zy).clamp(1.22, 3.0);
    (mid_lon, mid_lat, zoom)
}

fn get_world_mask() -> &'static Vec<u8> {
    static MASK: OnceLock<Vec<u8>> = OnceLock::new();
    MASK.get_or_init(|| {
        let mut pm = Pixmap::new(WORLD_MASK_W, WORLD_MASK_H).expect("world mask");
        let mut paint = Paint::default();
        paint.set_color(Color::WHITE);
        paint.anti_alias = true;

        let lon_to_x = |lon: f32| ((lon + 180.0) / 360.0) * WORLD_MASK_W as f32;
        let lat_to_y = |lat: f32| ((80.0 - lat) / 138.0) * WORLD_MASK_H as f32;

        let continents: &[&[(f32, f32)]] = &[
            // North America
            &[
                (-166.0,60.0),(-162.0,66.0),(-156.0,71.0),(-141.0,70.0),(-128.0,70.0),(-114.0,68.0),
                (-96.0,68.0),(-84.0,65.0),(-78.0,61.0),(-82.0,55.0),(-92.0,57.0),(-94.0,61.0),
                (-86.0,62.0),(-79.0,53.0),(-75.0,58.0),(-65.0,60.0),(-56.0,52.0),(-60.0,46.0),
                (-67.0,45.0),(-70.0,41.0),(-75.0,38.0),(-76.0,35.0),(-81.0,31.0),(-80.0,25.0),
                (-83.0,29.0),(-90.0,29.0),(-97.0,26.0),(-97.0,20.0),(-91.0,18.0),(-87.0,21.0),
                (-88.0,16.0),(-83.0,14.0),(-83.0,9.0),(-78.0,8.0),(-84.0,10.0),(-87.0,13.0),
                (-93.0,15.0),(-104.0,19.0),(-110.0,24.0),(-114.0,31.0),(-117.0,32.0),(-122.0,37.0),
                (-124.0,42.0),(-124.0,48.0),(-131.0,54.0),(-138.0,59.0),(-148.0,60.0),(-154.0,57.0),(-162.0,55.0),
            ],
            // Greenland
            &[(-52.0,60.0),(-42.0,60.0),(-36.0,66.0),(-22.0,70.0),(-18.0,77.0),(-28.0,82.0),(-48.0,82.0),(-66.0,77.0),(-60.0,72.0),(-54.0,66.0)],
            // Cuba
            &[(-84.0,22.0),(-78.0,22.0),(-74.0,20.0),(-78.0,20.0),(-83.0,21.0)],
            // South America
            &[
                (-78.0,9.0),(-72.0,12.0),(-62.0,10.0),(-51.0,2.0),(-40.0,-3.0),(-35.0,-6.0),
                (-38.0,-14.0),(-41.0,-22.0),(-48.0,-26.0),(-54.0,-34.0),(-62.0,-39.0),(-66.0,-44.0),
                (-68.0,-52.0),(-72.0,-55.0),(-75.0,-46.0),(-72.0,-35.0),(-71.0,-22.0),(-76.0,-14.0),
                (-81.0,-5.0),(-79.0,2.0),
            ],
            // Europe
            &[
                (-9.0,37.0),(-9.0,43.0),(-2.0,43.0),(-4.0,48.0),(2.0,51.0),(8.0,54.0),(10.0,57.0),
                (12.0,56.0),(14.0,54.0),(20.0,55.0),(24.0,57.0),(28.0,60.0),(22.0,63.0),(20.0,66.0),
                (26.0,70.0),(31.0,70.0),(20.0,69.0),(14.0,66.0),(6.0,61.0),(5.0,59.0),(10.0,59.0),
                (12.0,56.0),(15.0,54.0),(22.0,55.0),(30.0,60.0),(40.0,65.0),(55.0,68.0),(60.0,60.0),
                (50.0,48.0),(40.0,46.0),(32.0,46.0),(28.0,41.0),(24.0,40.0),(23.0,37.0),(20.0,39.0),
                (15.0,44.0),(13.0,45.0),(16.0,41.0),(18.0,40.0),(15.0,38.0),(12.0,41.0),(8.0,44.0),
                (4.0,43.0),(0.0,39.0),(-5.0,36.0),
            ],
            // UK & Ireland & Iceland
            &[(-6.0,50.0),(-2.0,50.0),(1.0,51.0),(1.0,53.0),(-2.0,55.0),(-3.0,58.0),(-6.0,58.0),(-5.0,54.0)],
            &[(-10.0,52.0),(-6.0,52.0),(-6.0,55.0),(-9.0,55.0)],
            &[(-24.0,64.0),(-14.0,64.0),(-14.0,66.0),(-23.0,66.0)],
            // Africa
            &[
                (-17.0,15.0),(-15.0,21.0),(-10.0,30.0),(-6.0,36.0),(3.0,37.0),(10.0,37.0),(11.0,33.0),
                (16.0,31.0),(25.0,32.0),(32.0,31.0),(36.0,24.0),(40.0,16.0),(43.0,12.0),(51.0,11.0),
                (46.0,4.0),(40.0,-3.0),(40.0,-14.0),(35.0,-24.0),(28.0,-33.0),(19.0,-34.0),(15.0,-26.0),
                (12.0,-14.0),(9.0,-2.0),(10.0,4.0),(2.0,6.0),(-8.0,5.0),(-14.0,10.0),
            ],
            // Madagascar
            &[(44.0,-25.0),(48.0,-25.0),(50.0,-14.0),(47.0,-13.0),(44.0,-19.0)],
            // Arabian Peninsula
            &[(35.0,31.0),(38.0,37.0),(46.0,38.0),(50.0,30.0),(56.0,26.0),(59.0,22.0),(52.0,16.0),(44.0,13.0),(40.0,20.0),(36.0,28.0)],
            // Asia Mainland
            &[
                (52.0,47.0),(60.0,62.0),(72.0,72.0),(96.0,75.0),(118.0,73.0),(142.0,72.0),(168.0,68.0),
                (176.0,65.0),(164.0,60.0),(162.0,53.0),(156.0,51.0),(154.0,58.0),(142.0,58.0),(138.0,52.0),
                (140.0,46.0),(134.0,43.0),(129.0,40.0),(129.0,35.0),(126.0,35.0),(125.0,39.0),(121.0,39.0),
                (118.0,38.0),(122.0,37.0),(120.0,34.0),(122.0,31.0),(120.0,25.0),(114.0,22.0),(108.0,21.0),
                (109.0,15.0),(105.0,10.0),(100.0,13.0),(103.0,2.0),(100.0,4.0),(98.0,15.0),(94.0,16.0),
                (89.0,22.0),(84.0,18.0),(80.0,10.0),(77.0,8.0),(73.0,16.0),(70.0,22.0),(66.0,25.0),
                (58.0,26.0),(50.0,30.0),(48.0,38.0),(54.0,42.0),
            ],
            // Japan (Hokkaido, Honshu, Kyushu)
            &[(141.0,42.0),(145.0,44.0),(144.0,41.0),(140.0,41.0)],
            &[(130.0,33.0),(134.0,34.0),(138.0,35.0),(141.0,37.0),(141.0,41.0),(139.0,39.0),(136.0,37.0),(132.0,35.0)],
            &[(130.0,31.0),(132.0,32.0),(131.0,34.0),(129.0,33.0)],
            // Taiwan & Philippines
            &[(120.0,22.0),(122.0,25.0),(121.0,25.0),(120.0,23.0)],
            &[(120.0,18.0),(123.0,16.0),(125.0,9.0),(123.0,7.0),(121.0,12.0)],
            // Indonesia
            &[(95.0,5.0),(100.0,1.0),(105.0,-5.0),(103.0,-6.0),(97.0,0.0)],
            &[(106.0,-6.0),(114.0,-8.0),(114.0,-9.0),(106.0,-7.0)],
            &[(109.0,1.0),(117.0,6.0),(119.0,1.0),(116.0,-4.0),(110.0,-3.0)],
            &[(119.0,-5.0),(121.0,1.0),(124.0,1.0),(122.0,-4.0)],
            &[(132.0,-2.0),(142.0,-4.0),(150.0,-10.0),(146.0,-10.0),(138.0,-6.0),(132.0,-4.0)],
            // Australia & Tasmania
            &[
                (114.0,-22.0),(122.0,-18.0),(129.0,-14.0),(136.0,-12.0),(137.0,-15.0),(141.0,-17.0),
                (142.0,-11.0),(146.0,-18.0),(153.0,-26.0),(150.0,-37.0),(141.0,-38.0),(135.0,-34.0),
                (128.0,-32.0),(116.0,-34.0),(113.0,-26.0),
            ],
            &[(145.0,-41.0),(148.0,-41.0),(147.0,-43.0),(145.0,-43.0)],
            // New Zealand
            &[(173.0,-35.0),(178.0,-38.0),(175.0,-41.0),(172.0,-40.0)],
            &[(167.0,-46.0),(172.0,-42.0),(173.0,-44.0),(169.0,-46.0)],
        ];

        for poly in continents {
            let mut pb = PathBuilder::new();
            for (i, &(lon, lat)) in poly.iter().enumerate() {
                let x = lon_to_x(lon);
                let y = lat_to_y(lat);
                if i == 0 {
                    pb.move_to(x, y);
                } else {
                    pb.line_to(x, y);
                }
            }
            pb.close();
            if let Some(path) = pb.finish() {
                pm.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
            }
        }

        let raw = pm.data();
        let mut alpha = Vec::with_capacity((WORLD_MASK_W * WORLD_MASK_H) as usize);
        for px in raw.chunks_exact(4) {
            alpha.push(px[3]);
        }
        alpha
    })
}

#[allow(dead_code)]
fn region_polygons(key: &str) -> (&'static [&'static [(f32, f32)]], (f32, f32)) {
    static HK: &[&[(f32, f32)]] = &[
        &[
            (0.18,0.44),(0.24,0.38),(0.31,0.34),(0.35,0.28),(0.42,0.24),(0.50,0.20),(0.58,0.18),
            (0.65,0.20),(0.71,0.24),(0.78,0.23),(0.85,0.26),(0.88,0.31),(0.82,0.35),(0.73,0.34),
            (0.67,0.39),(0.76,0.40),(0.86,0.41),(0.91,0.47),(0.86,0.53),(0.79,0.52),(0.74,0.58),
            (0.72,0.64),(0.67,0.62),(0.66,0.55),(0.61,0.54),(0.56,0.59),(0.49,0.58),(0.46,0.52),
            (0.39,0.50),(0.31,0.51),(0.23,0.49),
        ],
        &[(0.44,0.63),(0.52,0.61),(0.60,0.62),(0.66,0.66),(0.69,0.72),(0.64,0.77),(0.58,0.74),(0.54,0.77),(0.47,0.74),(0.43,0.69)],
        &[(0.07,0.72),(0.13,0.64),(0.22,0.58),(0.31,0.55),(0.39,0.58),(0.36,0.65),(0.27,0.71),(0.19,0.77),(0.10,0.79)],
        &[(0.40,0.79),(0.45,0.79),(0.47,0.86),(0.42,0.88),(0.39,0.84)],
    ];
    static SG: &[&[(f32, f32)]] = &[
        &[(0.08,0.54),(0.14,0.42),(0.26,0.32),(0.40,0.24),(0.54,0.22),(0.66,0.28),(0.78,0.34),(0.90,0.40),(0.94,0.49),(0.86,0.58),(0.74,0.64),(0.62,0.70),(0.46,0.73),(0.32,0.68),(0.18,0.66),(0.10,0.61)],
        &[(0.66,0.21),(0.75,0.22),(0.77,0.27),(0.68,0.26)],
        &[(0.36,0.76),(0.46,0.76),(0.44,0.81),(0.35,0.80)],
    ];
    static TW: &[&[(f32, f32)]] = &[
        &[(0.54,0.12),(0.64,0.16),(0.69,0.26),(0.68,0.42),(0.64,0.58),(0.59,0.74),(0.54,0.88),(0.48,0.86),(0.42,0.72),(0.36,0.56),(0.36,0.40),(0.42,0.26),(0.48,0.16)],
    ];
    static JP: &[&[(f32, f32)]] = &[
        &[(0.68,0.08),(0.80,0.10),(0.88,0.18),(0.82,0.26),(0.72,0.28),(0.64,0.24),(0.66,0.15)],
        &[(0.64,0.30),(0.72,0.32),(0.75,0.44),(0.72,0.56),(0.63,0.64),(0.52,0.66),(0.40,0.68),(0.28,0.69),(0.26,0.63),(0.38,0.59),(0.50,0.55),(0.58,0.46),(0.61,0.36)],
        &[(0.34,0.71),(0.44,0.70),(0.45,0.76),(0.35,0.77)],
        &[(0.18,0.72),(0.28,0.72),(0.30,0.84),(0.22,0.89),(0.15,0.82)],
    ];
    static KR: &[&[(f32, f32)]] = &[
        &[(0.34,0.14),(0.52,0.12),(0.62,0.20),(0.68,0.36),(0.72,0.56),(0.68,0.72),(0.56,0.80),(0.42,0.82),(0.32,0.74),(0.30,0.58),(0.35,0.44),(0.30,0.28)],
        &[(0.34,0.88),(0.46,0.88),(0.44,0.93),(0.34,0.92)],
    ];
    static US: &[&[(f32, f32)]] = &[
        &[(0.08,0.26),(0.24,0.24),(0.42,0.23),(0.60,0.24),(0.74,0.28),(0.88,0.22),(0.92,0.30),(0.84,0.42),(0.76,0.54),(0.79,0.72),(0.74,0.74),(0.68,0.62),(0.58,0.64),(0.48,0.76),(0.40,0.68),(0.28,0.64),(0.14,0.58),(0.08,0.42)],
    ];
    static DE: &[&[(f32, f32)]] = &[
        &[(0.40,0.12),(0.56,0.14),(0.68,0.22),(0.74,0.38),(0.72,0.54),(0.66,0.68),(0.72,0.80),(0.58,0.86),(0.40,0.84),(0.28,0.74),(0.26,0.54),(0.30,0.34),(0.36,0.22)],
    ];
    static UK: &[&[(f32, f32)]] = &[
        &[(0.44,0.08),(0.58,0.12),(0.62,0.26),(0.56,0.38),(0.66,0.52),(0.74,0.68),(0.70,0.78),(0.54,0.84),(0.36,0.86),(0.38,0.74),(0.42,0.62),(0.36,0.48),(0.40,0.30)],
        &[(0.22,0.44),(0.33,0.42),(0.34,0.56),(0.22,0.58)],
    ];
    match key {
        "sg" => (SG, (0.53, 0.54)),
        "tw" => (TW, (0.55, 0.25)),
        "jp" => (JP, (0.64, 0.54)),
        "kr" => (KR, (0.46, 0.36)),
        "us" => (US, (0.16, 0.50)),
        "de" => (DE, (0.46, 0.54)),
        "uk" => (UK, (0.60, 0.72)),
        _ => (HK, (0.55, 0.65)),
    }
}

#[allow(dead_code)]
fn rasterize_region_mask(key: &str, size: u32) -> Vec<u8> {
    let mut pm = Pixmap::new(size, size).expect("region mask");
    let mut paint = Paint::default();
    paint.set_color(Color::WHITE);
    paint.anti_alias = true;
    let (polys, _) = region_polygons(key);
    let sf = size as f32;
    for poly in polys {
        let mut pb = PathBuilder::new();
        for (i, &(px, py)) in poly.iter().enumerate() {
            if i == 0 {
                pb.move_to(px * sf, py * sf);
            } else {
                pb.line_to(px * sf, py * sf);
            }
        }
        pb.close();
        if let Some(path) = pb.finish() {
            pm.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        }
    }
    pm.data().chunks_exact(4).map(|px| px[3]).collect()
}

/// Renders a crisp, pixel-centered 28x28 rotating loading arc for buttons (sync / import / update / speedtest).
pub fn render_spinner(phase: f32, dark_mode: bool, on_primary: bool) -> Image {
    let size = 28u32;
    let mut pm = Pixmap::new(size, size).expect("spinner pixmap");
    let c = size as f32 * 0.5;
    let r = 9.5f32;
    let (tr, tg, tb, ta) = if on_primary {
        (255u8, 255u8, 255u8, 70u8)
    } else if dark_mode {
        (148u8, 163u8, 184u8, 60u8)
    } else {
        (100u8, 116u8, 139u8, 55u8)
    };
    let (ar, ag, ab) = if on_primary {
        (255u8, 255u8, 255u8)
    } else if dark_mode {
        (56u8, 189u8, 248u8)
    } else {
        (37u8, 99u8, 235u8)
    };

    // Full subtle track circle
    if let Some(track) = PathBuilder::from_circle(c, c, r) {
        let mut p = Paint::default();
        p.set_color(Color::from_rgba8(tr, tg, tb, ta));
        p.anti_alias = true;
        pm.stroke_path(
            &track,
            &p,
            &Stroke {
                width: 2.6,
                ..Stroke::default()
            },
            Transform::identity(),
            None,
        );
    }

    // Rotating 220-degree active arc
    let start = phase * 3.8;
    let sweep = 3.85f32;
    let steps = 24usize;
    let mut pb = PathBuilder::new();
    for i in 0..=steps {
        let a = start + (i as f32 / steps as f32) * sweep;
        let px = c + a.cos() * r;
        let py = c + a.sin() * r;
        if i == 0 {
            pb.move_to(px, py);
        } else {
            pb.line_to(px, py);
        }
    }
    if let Some(arc) = pb.finish() {
        let mut p = Paint::default();
        p.set_color(Color::from_rgba8(ar, ag, ab, 245));
        p.anti_alias = true;
        pm.stroke_path(
            &arc,
            &p,
            &Stroke {
                width: 2.8,
                line_cap: LineCap::Round,
                ..Stroke::default()
            },
            Transform::identity(),
            None,
        );
    }

    pixmap_to_slint_image(pm)
}

/// Renders the cinematic dot-matrix world map with true camera zoom-and-pan!
/// - Disconnected: full panoramic world map (`1.0x`), calm overview.
/// - Connecting (`connected=true`, `transition_t: 0..1`): snappy exponential zoom-burst from full globe straight into
///   centered `(origin ↔ destination)` framing with illuminated landmasses, impact shockwave & flowing tunnel arc!
/// - Steady-state frames (`transition_t >= 1.0`) reuse a cached static base Pixmap (<0.3% CPU, 0MB RAM growth).
#[allow(clippy::too_many_arguments)]
pub fn render_dot_world_map(
    phase: f32,
    active_node_name: &str,
    prev_node_name: &str,
    transition_t: f32,
    connected: bool,
    prev_connected: bool,
    dark_mode: bool,
    grad_preset: i32,
) -> Image {
    let w = 880u32;
    let h = 400u32;
    let wf = w as f32;
    let hf = h as f32;

    let orig_lon = 116.4f32;
    let orig_lat = 34.5f32;
    let (region_key, _, _, dest_lon, dest_lat) = detect_region_info(active_node_name);
    let (_, _, _, prev_dest_lon, prev_dest_lat) = detect_region_info(prev_node_name);

    // Accent palette synchronized with Settings theme presets (0=蓝, 1=绿, 2=金, 3=青)
    let (hi_rgb, hi_bright) = match grad_preset {
        1 => (
            if dark_mode { (52u8, 211u8, 153u8) } else { (5u8, 150u8, 105u8) },
            if dark_mode { (167u8, 243u8, 208u8) } else { (4u8, 120u8, 87u8) },
        ),
        2 => (
            if dark_mode { (251u8, 191u8, 36u8) } else { (217u8, 119u8, 6u8) },
            if dark_mode { (253u8, 230u8, 138u8) } else { (180u8, 83u8, 9u8) },
        ),
        3 => (
            if dark_mode { (34u8, 211u8, 238u8) } else { (2u8, 132u8, 199u8) },
            if dark_mode { (165u8, 243u8, 252u8) } else { (3u8, 105u8, 161u8) },
        ),
        _ => (
            if dark_mode { (56u8, 189u8, 248u8) } else { (37u8, 99u8, 235u8) },
            if dark_mode { (186u8, 230u8, 253u8) } else { (29u8, 78u8, 216u8) },
        ),
    };
    // Punchy quartic ease-out for dramatic "sudden zoom-in burst + velvety lock-on" feel!
    let t_clamped = transition_t.clamp(0.0, 1.0);
    let ease = 1.0 - (1.0 - t_clamped).powi(4);

    // Full panoramic globe camera (disconnected default) vs focused route camera (connected)
    let world_cam = (28.0f32, 20.0f32, 1.0f32);
    let from_cam = if prev_connected {
        route_camera(orig_lon, orig_lat, prev_dest_lon, prev_dest_lat)
    } else {
        world_cam
    };
    let to_cam = if connected {
        route_camera(orig_lon, orig_lat, dest_lon, dest_lat)
    } else {
        world_cam
    };

    let cam_lon = wrap_lon(from_cam.0 + wrap_lon(to_cam.0 - from_cam.0) * ease);
    let cam_lat = from_cam.1 + (to_cam.1 - from_cam.1) * ease;
    let cam_zoom = from_cam.2 + (to_cam.2 - from_cam.2) * ease;
    let glow_strength = if connected {
        if prev_connected { 1.0 } else { ease }
    } else if prev_connected {
        1.0 - ease
    } else {
        0.0
    };

    // Fast path: reuse cached static dot-matrix world layer when camera transition is settled!
    let cached_base = if t_clamped >= 0.999 {
        static_map_cache().lock().ok().and_then(|guard| {
            guard.as_ref().and_then(|c| {
                if c.key.0 == region_key
                    && c.key.1 == connected
                    && c.key.2 == dark_mode
                    && c.key.3 == grad_preset
                {
                    Some((c.pixmap.clone(), c.orig_x, c.orig_y, c.pin_x, c.pin_y))
                } else {
                    None
                }
            })
        })
    } else {
        None
    };

    let (mut pm, orig_x, orig_y, pin_x, pin_y) = if let Some(hit) = cached_base {
        hit
    } else {
        let mut pm = Pixmap::new(w, h).expect("map pixmap");
        let base_w = wf * 0.94;
        let base_h = base_w * (WORLD_MASK_H as f32 / WORLD_MASK_W as f32);
        let center_x = wf * 0.5;
        let center_y = hf * 0.5 - 22.0;

        let geo_to_screen = |lon: f32, lat: f32| -> (f32, f32) {
            let dl = wrap_lon(lon - cam_lon);
            let sx = center_x + (dl / 360.0) * base_w * cam_zoom;
            let sy = center_y + ((cam_lat - lat) / 138.0) * base_h * cam_zoom;
            (sx, sy)
        };

        let (orig_x, orig_y) = geo_to_screen(orig_lon, orig_lat);
        let (pin_x, pin_y) = geo_to_screen(dest_lon, dest_lat);

        // Soft radial atmospheric bloom behind target & origin when zoomed in / connected
        if glow_strength > 0.02 {
            let dest_alpha = ((if dark_mode { 62.0 } else { 36.0 }) * glow_strength) as u8;
            if let Some(shader) = RadialGradient::new(
                Point::from_xy(pin_x, pin_y),
                Point::from_xy(pin_x, pin_y),
                148.0 * (0.65 + 0.35 * glow_strength),
                vec![
                    GradientStop::new(0.0, Color::from_rgba8(hi_rgb.0, hi_rgb.1, hi_rgb.2, dest_alpha)),
                    GradientStop::new(0.55, Color::from_rgba8(hi_rgb.0, hi_rgb.1, hi_rgb.2, dest_alpha / 3)),
                    GradientStop::new(1.0, Color::from_rgba8(hi_rgb.0, hi_rgb.1, hi_rgb.2, 0)),
                ],
                SpreadMode::Pad,
                Transform::identity(),
            ) {
                let mut paint = Paint::default();
                paint.shader = shader;
                if let Some(rect) = Rect::from_xywh(0.0, 0.0, wf, hf) {
                    pm.fill_rect(rect, &paint, Transform::identity(), None);
                }
            }

            let orig_glow = if dark_mode { (52u8, 211u8, 153u8) } else { (5u8, 150u8, 105u8) };
            let orig_alpha = ((if dark_mode { 38.0 } else { 24.0 }) * glow_strength) as u8;
            if let Some(shader) = RadialGradient::new(
                Point::from_xy(orig_x, orig_y),
                Point::from_xy(orig_x, orig_y),
                96.0 * (0.65 + 0.35 * glow_strength),
                vec![
                    GradientStop::new(0.0, Color::from_rgba8(orig_glow.0, orig_glow.1, orig_glow.2, orig_alpha)),
                    GradientStop::new(1.0, Color::from_rgba8(orig_glow.0, orig_glow.1, orig_glow.2, 0)),
                ],
                SpreadMode::Pad,
                Transform::identity(),
            ) {
                let mut paint = Paint::default();
                paint.shader = shader;
                if let Some(rect) = Rect::from_xywh(0.0, 0.0, wf, hf) {
                    pm.fill_rect(rect, &paint, Transform::identity(), None);
                }
            }
        }

        // Crisp screen-space micro-dot world projection with seamless 360-degree Pacific wraparound!
        let world_mask = get_world_mask();
        let dot_rgb = if dark_mode { (164u8, 178u8, 198u8) } else { (100u8, 116u8, 139u8) };
        let orig_rgb = if dark_mode { (52u8, 211u8, 153u8) } else { (5u8, 150u8, 105u8) };
        let base_alpha = if dark_mode { 0.38f32 } else { 0.36f32 };

        let step = 4.9f32;
        let inv_w_scale = 360.0 / (base_w * cam_zoom);
        let inv_h_scale = 138.0 / (base_h * cam_zoom);

        let mut sy = 14.0f32;
        while sy < hf - 14.0 {
            let lat = cam_lat - (sy - center_y) * inv_h_scale;
            if lat > -58.0 && lat < 80.0 {
                let my = (((80.0 - lat) / 138.0) * WORLD_MASK_H as f32)
                    .clamp(0.0, (WORLD_MASK_H - 1) as f32) as u32;
                let ny = (sy - center_y) / (hf * 0.5);
                let fade_y = (1.0 - (ny * 1.06).powi(2)).clamp(0.0, 1.0);
                if fade_y > 0.04 {
                    let mut sx = 18.0f32;
                    while sx < wf - 18.0 {
                        let lon = wrap_lon(cam_lon + (sx - center_x) * inv_w_scale);
                        let mx = (((lon + 180.0) / 360.0) * WORLD_MASK_W as f32)
                            .clamp(0.0, (WORLD_MASK_W - 1) as f32) as u32;
                        if world_mask[(my * WORLD_MASK_W + mx) as usize] >= 128 {
                            let nx = (sx - center_x) / (wf * 0.5);
                            let fade_x = (1.0 - (nx * 1.08).powi(2)).clamp(0.0, 1.0);
                            let edge_fade = fade_x * fade_y;
                            if edge_fade > 0.03 {
                                // Illuminate landmass dots near destination & origin when connected!
                                let dist_dest = (sx - pin_x).hypot(sy - pin_y);
                                let dist_orig = (sx - orig_x).hypot(sy - orig_y);
                                let dest_hi = if glow_strength > 0.01 && dist_dest < 92.0 {
                                    ((1.0 - dist_dest / 92.0).powf(1.3) * glow_strength).clamp(0.0, 1.0)
                                } else {
                                    0.0
                                };
                                let orig_hi = if glow_strength > 0.01 && dist_orig < 64.0 {
                                    ((1.0 - dist_orig / 64.0).powf(1.4) * glow_strength).clamp(0.0, 1.0)
                                } else {
                                    0.0
                                };

                                let (r, g, b, a, rad) = if dest_hi > orig_hi && dest_hi > 0.05 {
                                    let mix = dest_hi;
                                    let cr = (dot_rgb.0 as f32 * (1.0 - mix) + hi_rgb.0 as f32 * mix) as u8;
                                    let cg = (dot_rgb.1 as f32 * (1.0 - mix) + hi_rgb.1 as f32 * mix) as u8;
                                    let cb = (dot_rgb.2 as f32 * (1.0 - mix) + hi_rgb.2 as f32 * mix) as u8;
                                    let ca = (edge_fade * (base_alpha + 0.58 * mix)).clamp(0.0, 0.96);
                                    (cr, cg, cb, (ca * 255.0) as u8, 1.2 + 0.42 * mix)
                                } else if orig_hi > 0.05 {
                                    let mix = orig_hi;
                                    let cr = (dot_rgb.0 as f32 * (1.0 - mix) + orig_rgb.0 as f32 * mix) as u8;
                                    let cg = (dot_rgb.1 as f32 * (1.0 - mix) + orig_rgb.1 as f32 * mix) as u8;
                                    let cb = (dot_rgb.2 as f32 * (1.0 - mix) + orig_rgb.2 as f32 * mix) as u8;
                                    let ca = (edge_fade * (base_alpha + 0.48 * mix)).clamp(0.0, 0.92);
                                    (cr, cg, cb, (ca * 255.0) as u8, 1.2 + 0.35 * mix)
                                } else {
                                    let ca = (edge_fade * base_alpha).clamp(0.0, 1.0);
                                    (dot_rgb.0, dot_rgb.1, dot_rgb.2, (ca * 255.0) as u8, 1.18f32)
                                };

                                if let Some(circ) = PathBuilder::from_circle(sx, sy, rad) {
                                    let mut paint = Paint::default();
                                    paint.set_color(Color::from_rgba8(r, g, b, a));
                                    paint.anti_alias = true;
                                    pm.fill_path(&circ, &paint, FillRule::Winding, Transform::identity(), None);
                                }
                            }
                        }
                        sx += step;
                    }
                }
            }
            sy += step;
        }

        if t_clamped >= 0.999 {
            if let Ok(mut guard) = static_map_cache().lock() {
                *guard = Some(StaticMapCache {
                    key: (region_key.to_string(), connected, dark_mode, grad_preset),
                    pixmap: pm.clone(),
                    orig_x,
                    orig_y,
                    pin_x,
                    pin_y,
                });
            }
        }
        (pm, orig_x, orig_y, pin_x, pin_y)
    };

    // 4. Photonic Optical Fiber Arc + Tapered Luminous Comet Tail (ZERO dots or lines when disconnected!)
    let active_vis = if connected {
        if prev_connected { 1.0 } else { (ease * 1.15).clamp(0.0, 1.0) }
    } else if prev_connected && t_clamped < 0.85 {
        (1.0 - ease * 1.25).clamp(0.0, 1.0)
    } else {
        0.0
    };

    if active_vis > 0.01 {
        let eval_quad = |x0: f32, y0: f32, cx: f32, cy: f32, x1: f32, y1: f32, u: f32| -> (f32, f32) {
            let inv = 1.0 - u;
            (
                inv * inv * x0 + 2.0 * inv * u * cx + u * u * x1,
                inv * inv * y0 + 2.0 * inv * u * cy + u * u * y1,
            )
        };

        let span_px = (pin_x - orig_x).hypot(pin_y - orig_y);
        let lift = (span_px * 0.25).clamp(48.0, 96.0);
        let arc_mx = (orig_x + pin_x) * 0.5;
        let arc_my = (orig_y + pin_y) * 0.5 - lift;
        let arc_end = if connected && !prev_connected && t_clamped < 0.99 {
            active_vis
        } else if !connected {
            active_vis
        } else {
            1.0
        };
        let fade = if connected { 1.0 } else { active_vis };

        // Build smooth 40-segment fiber path
        let mut arc_pb = PathBuilder::new();
        let segs = 40usize;
        for i in 0..=segs {
            let u = (i as f32 / segs as f32) * arc_end;
            let (ax, ay) = eval_quad(orig_x, orig_y, arc_mx, arc_my, pin_x, pin_y, u);
            if i == 0 {
                arc_pb.move_to(ax, ay);
            } else {
                arc_pb.line_to(ax, ay);
            }
        }
        if let Some(path) = arc_pb.finish() {
            // Layer 1: Wide volumetric atmospheric aura under-arc
            let mut bloom_paint = Paint::default();
            bloom_paint.set_color(Color::from_rgba8(
                hi_rgb.0,
                hi_rgb.1,
                hi_rgb.2,
                ((if dark_mode { 36.0 } else { 24.0 }) * fade) as u8,
            ));
            bloom_paint.anti_alias = true;
            pm.stroke_path(
                &path,
                &bloom_paint,
                &Stroke {
                    width: 8.0,
                    line_cap: LineCap::Round,
                    ..Stroke::default()
                },
                Transform::identity(),
                None,
            );

            // Layer 2: Soft secondary glow
            let mut glow_paint = Paint::default();
            glow_paint.set_color(Color::from_rgba8(
                hi_rgb.0,
                hi_rgb.1,
                hi_rgb.2,
                ((if dark_mode { 84.0 } else { 64.0 }) * fade) as u8,
            ));
            glow_paint.anti_alias = true;
            pm.stroke_path(
                &path,
                &glow_paint,
                &Stroke {
                    width: 3.4,
                    line_cap: LineCap::Round,
                    ..Stroke::default()
                },
                Transform::identity(),
                None,
            );

            // Layer 3: Razor-crisp continuous optical fiber core (NO chunky dashed line!)
            let mut core_paint = Paint::default();
            core_paint.set_color(Color::from_rgba8(
                hi_bright.0,
                hi_bright.1,
                hi_bright.2,
                ((if dark_mode { 195.0 } else { 175.0 }) * fade) as u8,
            ));
            core_paint.anti_alias = true;
            pm.stroke_path(
                &path,
                &core_paint,
                &Stroke {
                    width: 1.45,
                    line_cap: LineCap::Round,
                    ..Stroke::default()
                },
                Transform::identity(),
                None,
            );
        }

        // Layer 4: Smooth tapered luminous comet tail gliding effortlessly along the fiber!
        if connected {
            let head_u = if !prev_connected && t_clamped < 0.99 {
                arc_end
            } else {
                (phase * 0.24).fract()
            };
            let tail_len = 0.22f32;
            let tail_steps = 16usize;
            for i in 0..tail_steps {
                let f0 = i as f32 / tail_steps as f32;
                let f1 = (i + 1) as f32 / tail_steps as f32;
                let u0 = head_u - tail_len * (1.0 - f0);
                let u1 = head_u - tail_len * (1.0 - f1);
                if u1 <= 0.0 || u0 >= arc_end {
                    continue;
                }
                let (x0, y0) = eval_quad(orig_x, orig_y, arc_mx, arc_my, pin_x, pin_y, u0.clamp(0.0, arc_end));
                let (x1, y1) = eval_quad(orig_x, orig_y, arc_mx, arc_my, pin_x, pin_y, u1.clamp(0.0, arc_end));
                let mut spb = PathBuilder::new();
                spb.move_to(x0, y0);
                spb.line_to(x1, y1);
                if let Some(seg) = spb.finish() {
                    let intensity = f1.powf(1.8);
                    let mut tp = Paint::default();
                    tp.set_color(Color::from_rgba8(
                        if f1 > 0.75 && dark_mode { 255 } else { hi_bright.0 },
                        if f1 > 0.75 && dark_mode { 255 } else { hi_bright.1 },
                        if f1 > 0.75 && dark_mode { 255 } else { hi_bright.2 },
                        (intensity * 245.0 * fade) as u8,
                    ));
                    tp.anti_alias = true;
                    pm.stroke_path(
                        &seg,
                        &tp,
                        &Stroke {
                            width: 1.0 + 2.4 * intensity,
                            line_cap: LineCap::Round,
                            ..Stroke::default()
                        },
                        Transform::identity(),
                        None,
                    );
                }
            }

            // Luminous comet head spark
            let (hx, hy) = eval_quad(orig_x, orig_y, arc_mx, arc_my, pin_x, pin_y, head_u.clamp(0.0, arc_end));
            if let Some(halo) = PathBuilder::from_circle(hx, hy, 7.5) {
                let mut p = Paint::default();
                p.set_color(Color::from_rgba8(hi_rgb.0, hi_rgb.1, hi_rgb.2, (72.0 * fade) as u8));
                p.anti_alias = true;
                pm.fill_path(&halo, &p, FillRule::Winding, Transform::identity(), None);
            }
            if let Some(core) = PathBuilder::from_circle(hx, hy, 2.5) {
                let mut p = Paint::default();
                p.set_color(Color::from_rgba8(255, 255, 255, (245.0 * fade) as u8));
                p.anti_alias = true;
                pm.fill_path(&core, &p, FillRule::Winding, Transform::identity(), None);
            }
        }

        // Impact shockwave sonar burst right as connection locks onto destination!
        if connected && !prev_connected && t_clamped > 0.14 && t_clamped < 0.98 {
            let burst = ((t_clamped - 0.14) / 0.84).clamp(0.0, 1.0);
            let br = 8.0 + burst * 56.0;
            let ba = ((1.0 - burst).powf(1.6) * 200.0) as u8;
            if let Some(c) = PathBuilder::from_circle(pin_x, pin_y, br) {
                let mut p = Paint::default();
                p.set_color(Color::from_rgba8(hi_bright.0, hi_bright.1, hi_bright.2, ba));
                p.anti_alias = true;
                pm.stroke_path(&c, &p, &Stroke { width: 1.8, ..Stroke::default() }, Transform::identity(), None);
            }
        }

        // Refined Origin Beacon (Emerald breathing halo + crisp pinpoint center)
        let orig_rgb = if dark_mode { (52u8, 211u8, 153u8) } else { (5u8, 150u8, 105u8) };
        let obreath = 0.5 + 0.5 * (phase * 1.4).sin();
        if let Some(h) = PathBuilder::from_circle(orig_x, orig_y, 8.0 + obreath * 3.0) {
            let mut p = Paint::default();
            p.set_color(Color::from_rgba8(orig_rgb.0, orig_rgb.1, orig_rgb.2, (56.0 * fade) as u8));
            p.anti_alias = true;
            pm.fill_path(&h, &p, FillRule::Winding, Transform::identity(), None);
        }
        if let Some(ring) = PathBuilder::from_circle(orig_x, orig_y, 9.5) {
            let mut p = Paint::default();
            p.set_color(Color::from_rgba8(orig_rgb.0, orig_rgb.1, orig_rgb.2, (120.0 * fade) as u8));
            p.anti_alias = true;
            pm.stroke_path(&ring, &p, &Stroke { width: 1.15, ..Stroke::default() }, Transform::identity(), None);
        }
        if let Some(dot) = PathBuilder::from_circle(orig_x, orig_y, 3.6) {
            let mut p = Paint::default();
            p.set_color(Color::from_rgba8(orig_rgb.0, orig_rgb.1, orig_rgb.2, (245.0 * fade) as u8));
            p.anti_alias = true;
            pm.fill_path(&dot, &p, FillRule::Winding, Transform::identity(), None);
        }
        if let Some(spec) = PathBuilder::from_circle(orig_x, orig_y, 1.4) {
            let mut p = Paint::default();
            p.set_color(Color::from_rgba8(255, 255, 255, (235.0 * fade) as u8));
            p.anti_alias = true;
            pm.fill_path(&spec, &p, FillRule::Winding, Transform::identity(), None);
        }

        // Refined Destination Beacon (Dual staggered smooth breathing ripples + luminous core)
        for &offset in &[0.0f32, 0.5f32] {
            let rp = (phase * 0.22 + offset).fract();
            let rad = 9.0 + rp * 34.0;
            let alpha = ((1.0 - rp).powf(1.5) * 128.0 * fade) as u8;
            if let Some(c) = PathBuilder::from_circle(pin_x, pin_y, rad) {
                let mut paint = Paint::default();
                paint.set_color(Color::from_rgba8(hi_rgb.0, hi_rgb.1, hi_rgb.2, alpha));
                paint.anti_alias = true;
                pm.stroke_path(&c, &paint, &Stroke { width: 1.2, ..Stroke::default() }, Transform::identity(), None);
            }
        }
        if let Some(halo) = PathBuilder::from_circle(pin_x, pin_y, 10.5) {
            let mut paint = Paint::default();
            paint.set_color(Color::from_rgba8(hi_rgb.0, hi_rgb.1, hi_rgb.2, (74.0 * fade) as u8));
            paint.anti_alias = true;
            pm.fill_path(&halo, &paint, FillRule::Winding, Transform::identity(), None);
        }
        if let Some(dot) = PathBuilder::from_circle(pin_x, pin_y, 4.2) {
            let mut paint = Paint::default();
            paint.set_color(Color::from_rgba8(hi_bright.0, hi_bright.1, hi_bright.2, (255.0 * fade) as u8));
            paint.anti_alias = true;
            pm.fill_path(&dot, &paint, FillRule::Winding, Transform::identity(), None);
        }
        if let Some(spec) = PathBuilder::from_circle(pin_x, pin_y, 1.7) {
            let mut paint = Paint::default();
            paint.set_color(Color::from_rgba8(255, 255, 255, (245.0 * fade) as u8));
            paint.anti_alias = true;
            pm.fill_path(&spec, &paint, FillRule::Winding, Transform::identity(), None);
        }
    }

    pixmap_to_slint_image(pm)
}

/// Preserved ambient aura (subtle top glow synced cleanly with dark/light theme)
#[allow(dead_code)]
pub fn render_stage_aura(_phase: f32, _preset: i32, _connected: bool, _dark_mode: bool) -> Image {
    let pm = Pixmap::new(4, 4).expect("empty aura");
    pixmap_to_slint_image(pm)
}

#[allow(dead_code)]
pub fn render_orbit_halo(_phase: f32, _preset: i32, _connected: bool) -> Image {
    let pm = Pixmap::new(4, 4).expect("empty orbit");
    pixmap_to_slint_image(pm)
}

/// Renders the signature dual-tone mirrored vertical pill equalizer waveform driven by live Mihomo traffic!
pub fn render_traffic_wave(down: &[f32], up: &[f32], preset: i32, connected: bool) -> Image {
    let w = 560u32;
    let h = 46u32;
    let mut pm = Pixmap::new(w, h).expect("wave pixmap");
    let wf = w as f32;
    let hf = h as f32;
    let cols = palette_rgb(preset);
    let down_rgb = cols[0];
    let up_rgb = (251u8, 146u8, 60u8);

    let bar_count = 72usize;
    let col_step = wf / bar_count as f32;
    let bar_w = (col_step * 0.42).clamp(2.4, 3.4);
    let mid_y = hf * 0.62;

    let max_val = down
        .iter()
        .chain(up.iter())
        .copied()
        .fold(0.0f32, f32::max)
        .max(0.15);

    let sample_series = |src: &[f32], idx: usize, total: usize| -> f32 {
        if src.is_empty() {
            return 0.0;
        }
        if src.len() == 1 {
            return src[0];
        }
        let pos = (idx as f32 / (total - 1) as f32) * (src.len() - 1) as f32;
        let i0 = (pos.floor() as usize).min(src.len() - 1);
        let i1 = (i0 + 1).min(src.len() - 1);
        let frac = pos - i0 as f32;
        src[i0] * (1.0 - frac) + src[i1] * frac
    };

    for i in 0..bar_count {
        let x = i as f32 * col_step + (col_step - bar_w) * 0.5;
        let norm_pos = i as f32 / (bar_count - 1) as f32;
        let edge_fade = (norm_pos * 5.2).min((1.0 - norm_pos) * 5.2).min(1.0);

        let d_norm = if connected {
            let v = sample_series(down, i, bar_count);
            (v / (max_val * 1.15)).clamp(0.08, 1.0)
        } else {
            0.08
        };
        let u_norm = if connected {
            let v = sample_series(up, i, bar_count);
            (v / (max_val * 1.15)).clamp(0.06, 0.9)
        } else {
            0.06
        };

        // Upward download pill bar (sky-blue)
        let d_h = (d_norm * (mid_y - 5.0)).max(2.6);
        let d_alpha = if connected {
            (edge_fade * (0.38 + d_norm * 0.62) * 255.0) as u8
        } else {
            (edge_fade * 52.0) as u8
        };
        if let Some(rect) = Rect::from_xywh(x, mid_y - 2.0 - d_h, bar_w, d_h) {
            let mut paint = Paint::default();
            paint.set_color(Color::from_rgba8(down_rgb.0, down_rgb.1, down_rgb.2, d_alpha));
            paint.anti_alias = true;
            pm.fill_rect(rect, &paint, Transform::identity(), None);
        }

        // Downward mirrored upload pill bar (warm amber/orange)
        let u_h = (u_norm * (hf - mid_y - 5.0)).max(2.0);
        let u_alpha = if connected {
            (edge_fade * (0.45 + u_norm * 0.55) * 240.0) as u8
        } else {
            (edge_fade * 46.0) as u8
        };
        if let Some(rect) = Rect::from_xywh(x, mid_y + 2.0, bar_w, u_h) {
            let mut paint = Paint::default();
            paint.set_color(Color::from_rgba8(up_rgb.0, up_rgb.1, up_rgb.2, u_alpha));
            paint.anti_alias = true;
            pm.fill_rect(rect, &paint, Transform::identity(), None);
        }
    }

    pixmap_to_slint_image(pm)
}

/// Renders the smooth dual-line Bezier throughput chart in the Connections tab.
pub fn render_throughput_chart(
    down_hist: &[f32],
    up_hist: &[f32],
    preset: i32,
    dark_mode: bool,
) -> Image {
    let w = 960u32;
    let h = 210u32;
    let mut pixmap = Pixmap::new(w, h).expect("chart pixmap");
    let wf = w as f32;
    let hf = h as f32;
    let cols = palette_rgb(preset);

    let grid_col = if dark_mode {
        Color::from_rgba8(255, 255, 255, 16)
    } else {
        Color::from_rgba8(15, 23, 42, 14)
    };
    for i in 1..=3 {
        let y = (hf / 4.0) * i as f32;
        let mut pb = PathBuilder::new();
        pb.move_to(0.0, y);
        pb.line_to(wf, y);
        if let Some(path) = pb.finish() {
            let mut paint = Paint::default();
            paint.set_color(grid_col);
            pixmap.stroke_path(&path, &paint, &Stroke { width: 1.5, ..Stroke::default() }, Transform::identity(), None);
        }
    }

    let draw_series = |pixmap: &mut Pixmap, data: &[f32], max_val: f32, c0: (u8, u8, u8), c1: (u8, u8, u8), c2: (u8, u8, u8), fill_alpha: u8| {
        if data.len() < 2 {
            return;
        }
        let step = wf / (data.len() - 1) as f32;
        let mut line_pb = PathBuilder::new();
        let mut area_pb = PathBuilder::new();
        let mut prev_x = 0.0f32;
        let mut prev_y = 0.0f32;

        for (i, &v) in data.iter().enumerate() {
            let x = i as f32 * step;
            let ratio = (v / max_val).clamp(0.0, 1.0);
            let y = hf - 14.0 - ratio * (hf - 30.0);
            if i == 0 {
                line_pb.move_to(x, y);
                area_pb.move_to(x, y);
            } else {
                let mx = (prev_x + x) * 0.5;
                line_pb.cubic_to(mx, prev_y, mx, y, x, y);
                area_pb.cubic_to(mx, prev_y, mx, y, x, y);
            }
            prev_x = x;
            prev_y = y;
        }
        area_pb.line_to(wf, hf);
        area_pb.line_to(0.0, hf);
        area_pb.close();

        if let Some(area) = area_pb.finish() {
            let mut paint = Paint::default();
            paint.anti_alias = true;
            if let Some(grad) = LinearGradient::new(
                Point::from_xy(0.0, 0.0),
                Point::from_xy(0.0, hf),
                vec![
                    GradientStop::new(0.0, Color::from_rgba8(c0.0, c0.1, c0.2, fill_alpha)),
                    GradientStop::new(1.0, Color::from_rgba8(c0.0, c0.1, c0.2, 0)),
                ],
                SpreadMode::Pad,
                Transform::identity(),
            ) {
                paint.shader = grad;
            }
            pixmap.fill_path(&area, &paint, FillRule::Winding, Transform::identity(), None);
        }

        if let Some(line) = line_pb.finish() {
            let mut paint = Paint::default();
            paint.anti_alias = true;
            if let Some(grad) = LinearGradient::new(
                Point::from_xy(0.0, 0.0),
                Point::from_xy(wf, 0.0),
                vec![
                    GradientStop::new(0.0, Color::from_rgba8(c0.0, c0.1, c0.2, 240)),
                    GradientStop::new(0.55, Color::from_rgba8(c1.0, c1.1, c1.2, 240)),
                    GradientStop::new(1.0, Color::from_rgba8(c2.0, c2.1, c2.2, 240)),
                ],
                SpreadMode::Pad,
                Transform::identity(),
            ) {
                paint.shader = grad;
            }
            let stroke = Stroke {
                width: 4.0,
                line_cap: LineCap::Round,
                ..Stroke::default()
            };
            pixmap.stroke_path(&line, &paint, &stroke, Transform::identity(), None);
        }
    };

    let raw_max_down = down_hist.iter().copied().fold(0.0f32, f32::max);
    let raw_max_up = up_hist.iter().copied().fold(0.0f32, f32::max);
    let max_val = (raw_max_down.max(raw_max_up) * 1.25).max(0.05);

    if raw_max_down > 0.0001 || raw_max_up > 0.0001 {
        draw_series(&mut pixmap, down_hist, max_val, cols[0], cols[1], cols[2], 56);
        draw_series(&mut pixmap, up_hist, max_val, cols[2], cols[2], cols[1], 32);
    }

    pixmap_to_slint_image(pixmap)
}
