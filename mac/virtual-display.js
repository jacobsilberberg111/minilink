// MiniLink virtual display for Macs with no monitor attached.
//
// macOS gives a headless Mac a placeholder display that Apple's own Screen Sharing app can draw
// on but other VNC viewers only see as black. This script creates a real virtual monitor through
// macOS's private CGVirtualDisplay API (the same one BetterDisplay and DeskPad use), makes it the
// main display, and keeps it alive for as long as the process runs.
//
// MiniLink installs it as a LaunchAgent so it runs in the logged-in user's session:
//   osascript -l JavaScript virtual-display.js <width> <height> [<ultraWidth> <ultraHeight>]
// The optional size is for Turbo Ultra: a Retina (HiDPI) mode that looks like ultraWidth x ultraHeight
// at 60 and 120 Hz, matched to the PC's screen. Turbo switches to it while Ultra is on.
// Everything it does is logged to stdout/stderr, which the LaunchAgent sends to a log file.

ObjC.import('Cocoa');
ObjC.import('CoreGraphics');

// libdispatch has no scripting bridge metadata, so bind the one function we need by hand.
// dispatch_get_main_queue() is a macro, but a global queue is what Chromium uses anyway.
const DISPATCH_QUEUE_PRIORITY_HIGH = 2;
let canGetGlobalQueue = false;
try {
  ObjC.bindFunction('dispatch_get_global_queue', ['id', ['long', 'unsigned long']]);
  canGetGlobalQueue = true;
} catch (e) {
  // Fall back to the main operation queue's dispatch queue in setQueue().
}

function log(msg) {
  console.log(`${new Date().toISOString()} ${msg}`);
}

function runFor(seconds) {
  $.NSRunLoop.currentRunLoop.runUntilDate($.NSDate.dateWithTimeIntervalSinceNow(seconds));
}

function nil(obj) {
  return !obj || (typeof obj.isNil === 'function' && obj.isNil());
}

function describe(desc) {
  const size = desc.sizeInMillimeters;
  return [
    `name=${desc.name.js}`,
    `max=${desc.maxPixelsWide}x${desc.maxPixelsHigh}`,
    `mm=${size ? `${Math.round(size.width)}x${Math.round(size.height)}` : '?'}`,
    `vendor=${desc.vendorID}`,
    `product=${desc.productID}`,
    `serial=${desc.serialNum}`,
    `queue=${nil(desc.queue) ? 'none' : 'set'}`,
    `colors=${desc.redPrimary && desc.redPrimary.x > 0 ? 'set' : 'none'}`,
  ].join(' ');
}

function setSize(desc, width, height) {
  // About 110 pixels per inch, like a typical desktop monitor.
  const w = (width / 110) * 25.4;
  const h = (height / 110) * 25.4;
  for (const value of [() => $.NSMakeSize(w, h), () => ({ width: w, height: h })]) {
    try {
      desc.setSizeInMillimeters(value());
      if (desc.sizeInMillimeters && desc.sizeInMillimeters.width > 0) return;
    } catch (e) {
      // Try the next way of passing a CGSize.
    }
  }
  log('note: could not set the physical size');
}

function dispatchQueues() {
  const queues = [];
  if (canGetGlobalQueue) {
    try { queues.push($.dispatch_get_global_queue(DISPATCH_QUEUE_PRIORITY_HIGH, 0)); } catch (e) { /* next */ }
  }
  try { queues.push($.NSOperationQueue.mainQueue.underlyingQueue); } catch (e) { /* none */ }
  return queues.filter((q) => !nil(q));
}

function setQueue(desc) {
  for (const queue of dispatchQueues()) {
    for (const setter of ['setDispatchQueue', 'setQueue']) {
      try {
        desc[setter](queue);
        if (!nil(desc.queue)) return;
      } catch (e) {
        // Try the other setter name.
      }
    }
  }
  log('note: could not attach a dispatch queue');
}

function point(x, y) {
  try {
    return $.NSMakePoint(x, y);
  } catch (e) {
    return { x, y };
  }
}

/** Color primaries from the Generic RGB profile, as BetterDummy and Chromium set them. */
function setColors(desc) {
  try {
    desc.setWhitePoint(point(0.95, 1.0));
    desc.setRedPrimary(point(0.454, 0.242));
    desc.setGreenPrimary(point(0.353, 0.674));
    desc.setBluePrimary(point(0.157, 0.084));
  } catch (e) {
    log(`note: could not set color primaries (${e})`);
  }
}

/** The chosen size first (macOS starts with it), then common sizes, like DeskPad's mode list. */
function modeSizes(width, height) {
  const sizes = [[width, height], [2560, 1440], [1920, 1080], [1600, 900], [1280, 720], [1920, 1200], [1440, 900]];
  const seen = new Set();
  return sizes.filter(([w, h]) => {
    const key = `${w}x${h}`;
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
}

function createDisplay(width, height, ultra, attempt) {
  const desc = $.CGVirtualDisplayDescriptor.alloc.init;
  desc.setName($('MiniLink Display'));
  // Leave headroom up to 4K like DeskPad and BetterDummy; the last attempt matches the modes exactly.
  // A Retina mode needs twice its size in pixels.
  const needW = Math.max(width, ultra ? ultra[0] * 2 : 0);
  const needH = Math.max(height, ultra ? ultra[1] * 2 : 0);
  const maxW = attempt < 2 ? Math.max(needW, 3840) : needW;
  const maxH = attempt < 2 ? Math.max(needH, 2160) : needH;
  desc.setMaxPixelsWide(maxW);
  desc.setMaxPixelsHigh(maxH);
  setSize(desc, maxW, maxH);
  setColors(desc);
  // macOS 14+ needs a non-zero vendor ID and a serial number unique to this display.
  desc.setVendorID(0x4d4c);
  desc.setProductID(0x0001 + attempt);
  desc.setSerialNum(0x4d4c0001 + attempt);
  setQueue(desc);
  log(`attempt ${attempt + 1}: ${describe(desc)}`);

  const display = $.CGVirtualDisplay.alloc.initWithDescriptor(desc);
  return nil(display) ? null : display;
}

function makeMain(id) {
  const before = $.CGMainDisplayID();
  if (before === id) {
    log(`display ${id} is already the main display`);
    return;
  }
  const config = Ref();
  let err = $.CGBeginDisplayConfiguration(config);
  if (err !== 0) {
    log(`could not start display configuration (error ${err})`);
    return;
  }
  // The main display is whichever one sits at the origin.
  $.CGConfigureDisplayOrigin(config[0], id, 0, 0);
  err = $.CGCompleteDisplayConfiguration(config[0], 1 /* kCGConfigureForSession */);
  log(`made display ${id} the main display: ${err === 0 ? 'ok' : `error ${err}`} (main was ${before}, now ${$.CGMainDisplayID()})`);
}

/**
 * A sleeping display sends Screen Sharing a black picture, and nothing wakes a display nobody can
 * see. Run caffeinate from inside this login session: -u wakes the display now and -d keeps it from
 * idle-sleeping for as long as this process (and so the virtual display) lives. A wake-up sent over
 * SSH doesn't reach the display on recent macOS, which is why this runs here.
 */
function keepAwake() {
  try {
    const pid = $.NSProcessInfo.processInfo.processIdentifier;
    const task = $.NSTask.launchedTaskWithLaunchPathArguments(
      $('/usr/bin/caffeinate'),
      $(['-d', '-u', '-w', String(pid)]),
    );
    log(`keeping the display awake (caffeinate pid ${task.processIdentifier})`);
  } catch (e) {
    log(`note: could not keep the display awake (${e})`);
  }
}

function run(argv) {
  const width = parseInt(argv[0], 10) || 1920;
  const height = parseInt(argv[1], 10) || 1080;
  const uw = parseInt(argv[2], 10);
  const uh = parseInt(argv[3], 10);
  const ultra = uw > 0 && uh > 0 ? [uw, uh] : null;
  log(`starting ${width}x${height}${ultra ? ` with a Turbo Ultra mode of ${uw}x${uh} (Retina)` : ''} on ${$.NSProcessInfo.processInfo.operatingSystemVersionString.js}`);

  let available = false;
  try {
    available = !!($.CGVirtualDisplayDescriptor && $.CGVirtualDisplay && $.CGVirtualDisplaySettings && $.CGVirtualDisplayMode);
  } catch (e) {
    // Reported below.
  }
  if (!available) {
    log('ERROR this version of macOS does not offer the CGVirtualDisplay API');
    return;
  }

  // Become a (hidden) app with a window-server connection, as DeskPad and BetterDisplay are,
  // before asking for a display.
  try {
    const app = $.NSApplication.sharedApplication;
    app.setActivationPolicy(1 /* NSApplicationActivationPolicyAccessory: no Dock icon */);
    app.finishLaunching;
  } catch (e) {
    log(`note: could not start as an app (${e}); continuing`);
  }
  log(`window server connection ready; current main display ${$.CGMainDisplayID()}`);

  let display = null;
  for (let attempt = 0; attempt < 3 && !display; attempt++) {
    display = createDisplay(width, height, ultra, attempt);
    if (!display) {
      log(`attempt ${attempt + 1}: macOS returned no display`);
      runFor(1.5);
    }
  }
  if (!display) {
    log('ERROR macOS refused to create the virtual display');
    return;
  }

  const settings = $.CGVirtualDisplaySettings.alloc.init;
  // HiDPI is only on when Turbo Ultra asked for a Retina mode; the everyday modes stay 1x, so the
  // normal stream doesn't carry 4x the pixels.
  settings.setHiDPI(ultra ? 1 : 0);
  const sizes = modeSizes(width, height);
  const modes = $.NSMutableArray.array;
  for (const [w, h] of sizes) modes.addObject($.CGVirtualDisplayMode.alloc.initWithWidthHeightRefreshRate(w, h, 60));
  if (ultra) {
    for (const hz of [120, 60]) modes.addObject($.CGVirtualDisplayMode.alloc.initWithWidthHeightRefreshRate(ultra[0], ultra[1], hz));
  }
  settings.setModes(modes);
  const applied = display.applySettings(settings);
  const id = display.displayID;
  log(`created virtual display ${id}; modes ${sizes.map(([w, h]) => `${w}x${h}`).join(', ')} @60Hz${ultra ? `, Ultra ${ultra[0]}x${ultra[1]} @120/60Hz` : ''} applied: ${applied}`);
  if (!id) {
    log('ERROR the virtual display has no ID, so macOS did not attach it');
    return;
  }

  // Give WindowServer a moment to attach the display before rearranging.
  runFor(2);
  makeMain(id);
  keepAwake();

  // Keep the process (and with it the display) alive. A port keeps the run loop from returning
  // immediately for lack of input sources.
  globalThis.minilinkDisplay = display;
  $.NSRunLoop.currentRunLoop.addPortForMode($.NSMachPort.port, $.NSDefaultRunLoopMode);
  log('running; the virtual display stays until this job is stopped');
  for (;;) {
    $.NSRunLoop.currentRunLoop.runModeBeforeDate($.NSDefaultRunLoopMode, $.NSDate.distantFuture);
  }
}
