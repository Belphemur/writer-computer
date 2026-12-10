// WKWebView scroll check: loads the playground `?scroll` page in the real engine, runs a
// JS-driven scrollTop animation, and reports frame gaps plus blank snapshots.
//   swiftc -O perf/wk-scroll.swift -o /tmp/wk-scroll && /tmp/wk-scroll <url> <variant> <pxPerSec>
import Cocoa
import WebKit

let css: [String: String] = [
  "base": "",
  "nowrap": ".cm-lineWrapping{white-space:pre!important}",
]
let args = CommandLine.arguments
let url = URL(string: args[1])!
let variant = args[2]
let speed = Double(args[3]) ?? 7500
let snapshots = args.count > 4 && args[4] == "snap" // snapshots perturb frame timing: off by default

final class D: NSObject, WKNavigationDelegate {
  var v: WKWebView!
  var blank = 0, snaps = 0
  func webView(_ w: WKWebView, didFinish n: WKNavigation!) {
    DispatchQueue.main.asyncAfter(deadline: .now() + 9) { self.run() }
  }
  func run() {
    let js = """
    const st = document.createElement('style'); st.textContent = css; document.head.appendChild(st);
    const sc = window.__scroller; window.__gaps = []; window.__done = false;
    let last = performance.now(), t0 = last, y0 = sc.scrollTop;
    const tick = (t) => { window.__gaps.push(t - last); last = t;
      sc.scrollTop = y0 + (t - t0) / 1000 * speed;
      if (t - t0 < 4000) requestAnimationFrame(tick); else window.__done = true; };
    requestAnimationFrame(tick); return 1;
    """
    v.callAsyncJavaScript(js, arguments: ["css": css[variant] ?? "", "speed": speed], in: nil, in: .page) { _ in
      self.sample()
    }
  }
  func sample() {
    v.evaluateJavaScript("window.__done") { r, _ in
      if (r as? Bool) == true { self.finish(); return }
      if !snapshots { DispatchQueue.main.asyncAfter(deadline: .now() + 0.2) { self.sample() }; return }
      let cfg = WKSnapshotConfiguration()
      self.v.takeSnapshot(with: cfg) { img, _ in
        if let img = img { self.snaps += 1; if self.isBlank(img) { self.blank += 1 } }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.05) { self.sample() }
      }
    }
  }
  // blank = the editor area (middle band) is a single flat colour
  func isBlank(_ img: NSImage) -> Bool {
    guard let cg = img.cgImage(forProposedRect: nil, context: nil, hints: nil) else { return false }
    let w = cg.width, h = cg.height
    guard let crop = cg.cropping(to: CGRect(x: w / 4, y: h / 4, width: w / 2, height: h / 2)) else { return false }
    let cs = CGColorSpaceCreateDeviceRGB()
    var px = [UInt8](repeating: 0, count: 4 * 64 * 64)
    let ctx = CGContext(data: &px, width: 64, height: 64, bitsPerComponent: 8, bytesPerRow: 256, space: cs, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    ctx.draw(crop, in: CGRect(x: 0, y: 0, width: 64, height: 64))
    var lo = 255, hi = 0
    for i in stride(from: 0, to: px.count, by: 4) { let g = Int(px[i]); lo = min(lo, g); hi = max(hi, g) }
    return hi - lo < 12
  }
  func finish() {
    v.evaluateJavaScript("(() => { const g = [...window.__gaps].sort((a,b)=>a-b); return JSON.stringify({frames: g.length, p50: g[Math.floor(g.length*.5)], p95: g[Math.floor(g.length*.95)], max: g.at(-1), over50: g.filter(x=>x>50).length, over33: g.filter(x=>x>33).length, scrollTop: window.__scroller.scrollTop, scrollHeight: window.__scroller.scrollHeight}) })()") { r, _ in
      print("variant=\(variant) speed=\(Int(speed)) snapshots=\(self.snaps) blankSnapshots=\(self.blank) \(r as? String ?? "?")")
      exit(0)
    }
  }
}
let app = NSApplication.shared
let d = D()
let w = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1200, height: 900), styleMask: [.titled], backing: .buffered, defer: false)
d.v = WKWebView(frame: w.contentView!.bounds)
d.v.navigationDelegate = d
w.contentView!.addSubview(d.v)
w.orderFrontRegardless()
d.v.load(URLRequest(url: url))
DispatchQueue.main.asyncAfter(deadline: .now() + 60) { print("timeout"); exit(1) }
app.run()
