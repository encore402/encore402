import * as THREE from "https://cdn.jsdelivr.net/npm/three@0.170.0/build/three.module.min.js";
import * as Motion from "https://cdn.jsdelivr.net/npm/motion@11.15.0/+esm";

const REDUCED_MOTION =
  typeof window !== "undefined" &&
  window.matchMedia &&
  window.matchMedia("(prefers-reduced-motion: reduce)").matches;

const TX_HASH_RE = /^[0-9a-fA-F]{64}$/;

function clamp(v, lo, hi) {
  return Math.max(lo, Math.min(hi, v));
}

function lerp(a, b, t) {
  return a + (b - a) * t;
}

function easeOutBack(t) {
  const c1 = 1.35;
  const c3 = c1 + 1;
  return 1 + c3 * Math.pow(t - 1, 3) + c1 * Math.pow(t - 1, 2);
}

function shortHash(hash, head = 8, tail = 6) {
  if (typeof hash !== "string" || !hash) return "—";
  if (hash.length <= head + tail + 3) return hash;
  return `${hash.slice(0, head)}…${hash.slice(-tail)}`;
}

function safeMs(val) {
  const n = Number(val);
  return Number.isFinite(n) && n >= 0 ? n : 0;
}

function formatMs(ms) {
  const n = Number(ms);
  if (!Number.isFinite(n)) return "—";
  return `${Math.round(n).toLocaleString("en-US")} ms`;
}

function createSoftGlowTexture(innerRgba, midRgba) {
  const size = 64;
  const c = document.createElement("canvas");
  c.width = size;
  c.height = size;
  const ctx = c.getContext("2d");
  if (!ctx) return null;
  const g = ctx.createRadialGradient(size / 2, size / 2, 0, size / 2, size / 2, size / 2);
  g.addColorStop(0, innerRgba);
  g.addColorStop(0.35, midRgba);
  g.addColorStop(1, "rgba(0, 0, 0, 0)");
  ctx.fillStyle = g;
  ctx.fillRect(0, 0, size, size);
  const tex = new THREE.CanvasTexture(c);
  tex.needsUpdate = true;
  return tex;
}

function supportsWebGL() {
  try {
    const c = document.createElement("canvas");
    return Boolean(
      window.WebGLRenderingContext &&
        (c.getContext("webgl2", { failIfMajorPerformanceCaveat: false }) ||
          c.getContext("webgl", { failIfMajorPerformanceCaveat: false })),
    );
  } catch {
    return false;
  }
}

/* ============================================================================
   1. MOTION CHOREOGRAPHY (HERO ENTRANCE, SCROLL REVEALS, STAT COUNTERS)
   ============================================================================ */

function initMotionChoreography() {
  if (REDUCED_MOTION || !Motion || typeof Motion.animate !== "function") return;
  const { animate, inView, stagger } = Motion;

  // Hero staggered entrance (gentle, crisp, never hides content if anything fails)
  const heroItems = document.querySelectorAll("[data-motion-hero]");
  if (heroItems.length > 0) {
    animate(
      heroItems,
      {
        opacity: [0, 1],
        transform: ["translateY(20px)", "translateY(0px)"],
      },
      {
        delay: stagger(0.085, { startDelay: 0.05 }),
        duration: 0.78,
        ease: [0.22, 1, 0.36, 1],
      },
    );
  }

  // Magic Stage macOS frame entrance
  const stageFrame = document.querySelector("#stage .window-frame");
  if (stageFrame) {
    inView(
      stageFrame,
      () => {
        animate(
          stageFrame,
          {
            opacity: [0.25, 1],
            transform: ["translateY(24px) scale(0.985)", "translateY(0px) scale(1)"],
          },
          { duration: 0.72, ease: [0.22, 1, 0.36, 1] },
        );
      },
      { amount: 0.12 },
    );
  }

  // Editorial section headers
  document.querySelectorAll(".editorial-header").forEach((hdr) => {
    inView(
      hdr,
      () => {
        animate(
          hdr,
          {
            opacity: [0, 1],
            transform: ["translateY(18px)", "translateY(0px)"],
          },
          { duration: 0.65, ease: [0.22, 1, 0.36, 1] },
        );
      },
      { amount: 0.2 },
    );
  });

  // Stat Strip staggered cells (exact verified numbers shown immediately — no count-up from 0)
  const statStrip = document.querySelector(".stat-strip");
  if (statStrip) {
    inView(
      statStrip,
      () => {
        const cells = statStrip.querySelectorAll(".stat-cell");
        animate(
          cells,
          {
            opacity: [0, 1],
            transform: ["translateY(16px)", "translateY(0px)"],
          },
          { delay: stagger(0.08), duration: 0.56, ease: [0.22, 1, 0.36, 1] },
        );
      },
      { amount: 0.25 },
    );
  }

  // Plain-English micro-glossary strip
  const glossaryStrip = document.querySelector(".glossary-strip");
  if (glossaryStrip) {
    inView(
      glossaryStrip,
      () => {
        animate(
          glossaryStrip.querySelectorAll(".glossary-item"),
          { opacity: [0, 1], transform: ["translateY(12px)", "translateY(0px)"] },
          { delay: stagger(0.06), duration: 0.48, ease: [0.22, 1, 0.36, 1] },
        );
      },
      { amount: 0.2 },
    );
  }

  // Comparison table rows stagger
  const moatTable = document.querySelector(".clean-table tbody");
  if (moatTable) {
    inView(
      moatTable,
      () => {
        const rows = moatTable.querySelectorAll("tr");
        animate(
          rows,
          {
            opacity: [0, 1],
            transform: ["translateX(-12px)", "translateX(0px)"],
          },
          { delay: stagger(0.06), duration: 0.5, ease: [0.22, 1, 0.36, 1] },
        );
      },
      { amount: 0.2 },
    );
  }

  // Tier rows & FAQ items & Pre-footer CTA
  const tierList = document.querySelector(".tier-list");
  if (tierList) {
    inView(
      tierList,
      () => {
        animate(
          tierList.querySelectorAll(".tier-row"),
          { opacity: [0, 1], transform: ["translateY(16px)", "translateY(0px)"] },
          { delay: stagger(0.1), duration: 0.58, ease: [0.22, 1, 0.36, 1] },
        );
      },
      { amount: 0.2 },
    );
  }

  const faqList = document.querySelector(".faq-list");
  if (faqList) {
    inView(
      faqList,
      () => {
        animate(
          faqList.querySelectorAll(".faq-item"),
          { opacity: [0, 1], transform: ["translateY(14px)", "translateY(0px)"] },
          { delay: stagger(0.08), duration: 0.52, ease: [0.22, 1, 0.36, 1] },
        );
      },
      { amount: 0.2 },
    );
  }

  const prefooter = document.querySelector(".prefooter-cta");
  if (prefooter) {
    inView(
      prefooter,
      () => {
        animate(
          prefooter,
          {
            opacity: [0.15, 1],
            transform: ["translateY(20px) scale(0.985)", "translateY(0px) scale(1)"],
          },
          { duration: 0.68, ease: [0.22, 1, 0.36, 1] },
        );
      },
      { amount: 0.2 },
    );
  }

  // Animate recovered A/B panels when app.js updates stage state
  window.addEventListener("encore:stage-state", (ev) => {
    const phase = ev.detail?.state;
    if (phase === "recovered") {
      const recovered = document.getElementById("stage-state-recovered");
      if (recovered && !recovered.hidden) {
        animate(
          recovered.querySelectorAll(".ab-panel, .verdict-bar"),
          { opacity: [0, 1], transform: ["translateY(12px)", "translateY(0px)"] },
          { delay: stagger(0.07), duration: 0.5, ease: [0.22, 1, 0.36, 1] },
        );
      }
    }
  });
}

/* ============================================================================
   2. HERO 3D THREE.JS SCENE: STELLAR ORBITAL RECOVERY VAULT
   ============================================================================ */

function initHeroThreeScene() {
  const heroSection = document.querySelector(".hero");
  const canvas = document.getElementById("hero-three-canvas");
  if (!heroSection || !canvas || !supportsWebGL()) return;

  let renderer;
  try {
    renderer = new THREE.WebGLRenderer({
      canvas,
      antialias: true,
      alpha: true,
      powerPreference: "high-performance",
    });
  } catch {
    return;
  }

  renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
  renderer.setClearColor(0x000000, 0);

  const scene = new THREE.Scene();
  const camera = new THREE.PerspectiveCamera(44, 1, 0.1, 100);
  camera.position.set(0, 0.75, 11.2);

  // Subtle depth rig
  const rootGroup = new THREE.Group();
  rootGroup.position.set(0, -0.1, -0.8);
  scene.add(rootGroup);

  const glowTex = createSoftGlowTexture("rgba(255,255,255,1)", "rgba(52,211,153,0.45)");
  const amberGlowTex = createSoftGlowTexture("rgba(255,255,255,1)", "rgba(251,191,36,0.55)");

  // --- Central AES-256 Vault Core (counter-rotating geodesic wireframe) ---
  const vaultGroup = new THREE.Group();
  rootGroup.add(vaultGroup);

  const outerIco = new THREE.IcosahedronGeometry(1.72, 1);
  const outerEdges = new THREE.EdgesGeometry(outerIco);
  const outerWireMat = new THREE.LineBasicMaterial({
    color: 0x34d399,
    transparent: true,
    opacity: 0.24,
  });
  const outerWire = new THREE.LineSegments(outerEdges, outerWireMat);
  vaultGroup.add(outerWire);

  const innerOct = new THREE.OctahedronGeometry(1.02, 0);
  const innerEdges = new THREE.EdgesGeometry(innerOct);
  const innerWireMat = new THREE.LineBasicMaterial({
    color: 0x818cf8,
    transparent: true,
    opacity: 0.28,
  });
  const innerWire = new THREE.LineSegments(innerEdges, innerWireMat);
  vaultGroup.add(innerWire);

  // Soft translucent core shell
  const coreMeshMat = new THREE.MeshBasicMaterial({
    color: 0x34d399,
    transparent: true,
    opacity: 0.045,
    wireframe: false,
  });
  const coreMesh = new THREE.Mesh(new THREE.IcosahedronGeometry(1.55, 1), coreMeshMat);
  vaultGroup.add(coreMesh);

  // --- Concentric Orbital Rings (Stellar Protocol 30 Orbit) ---
  const ringConfigs = [
    { radius: 2.85, tube: 0.013, color: 0x34d399, opacity: 0.34, rx: 1.18, ry: 0.22, speed: 0.16 },
    { radius: 4.15, tube: 0.011, color: 0x818cf8, opacity: 0.24, rx: 1.32, ry: -0.35, speed: -0.11 },
    { radius: 5.55, tube: 0.01, color: 0x38bdf8, opacity: 0.18, rx: 1.12, ry: 0.44, speed: 0.08 },
  ];

  const rings = ringConfigs.map((cfg) => {
    const grp = new THREE.Group();
    grp.rotation.x = cfg.rx;
    grp.rotation.y = cfg.ry;

    const geo = new THREE.TorusGeometry(cfg.radius, cfg.tube, 12, 128);
    const mat = new THREE.MeshBasicMaterial({
      color: cfg.color,
      transparent: true,
      opacity: cfg.opacity,
    });
    const mesh = new THREE.Mesh(geo, mat);
    grp.add(mesh);
    rootGroup.add(grp);
    return { grp, mat, cfg };
  });

  // --- Expanding Radar Pulse Ring (fires when dropped reply is recovered!) ---
  const pulseGeo = new THREE.RingGeometry(1.4, 1.52, 64);
  const pulseMat = new THREE.MeshBasicMaterial({
    color: 0x34d399,
    transparent: true,
    opacity: 0,
    side: THREE.DoubleSide,
    blending: THREE.AdditiveBlending,
    depthWrite: false,
  });
  const pulseRing = new THREE.Mesh(pulseGeo, pulseMat);
  pulseRing.rotation.x = Math.PI * 0.44;
  rootGroup.add(pulseRing);

  // --- Stellar Orbital Particle Field ---
  const starCount = 240;
  const starPos = new Float32Array(starCount * 3);
  const starColors = new Float32Array(starCount * 3);
  const cEmerald = new THREE.Color(0x34d399);
  const cIndigo = new THREE.Color(0x818cf8);
  const cCyan = new THREE.Color(0x38bdf8);
  const cWhite = new THREE.Color(0xe4e4e7);

  for (let i = 0; i < starCount; i += 1) {
    const angle = Math.random() * Math.PI * 2;
    const radius = 2.4 + Math.pow(Math.random(), 0.72) * 7.4;
    const ySpread = (Math.random() - 0.5) * 3.4;
    starPos[i * 3] = Math.cos(angle) * radius;
    starPos[i * 3 + 1] = ySpread;
    starPos[i * 3 + 2] = Math.sin(angle) * radius * 0.65;

    const pick = Math.random();
    const col = pick < 0.42 ? cEmerald : pick < 0.7 ? cIndigo : pick < 0.88 ? cCyan : cWhite;
    starColors[i * 3] = col.r;
    starColors[i * 3 + 1] = col.g;
    starColors[i * 3 + 2] = col.b;
  }

  const starGeo = new THREE.BufferGeometry();
  starGeo.setAttribute("position", new THREE.BufferAttribute(starPos, 3));
  starGeo.setAttribute("color", new THREE.BufferAttribute(starColors, 3));

  const starMat = new THREE.PointsMaterial({
    size: 0.22,
    map: glowTex,
    vertexColors: true,
    transparent: true,
    opacity: 0.72,
    blending: THREE.AdditiveBlending,
    depthWrite: false,
  });
  const starField = new THREE.Points(starGeo, starMat);
  rootGroup.add(starField);

  // Subtle constellation filaments connecting nearby orbital nodes
  const lineVerts = [];
  for (let i = 0; i < 95; i += 1) {
    const ax = starPos[i * 3];
    const ay = starPos[i * 3 + 1];
    const az = starPos[i * 3 + 2];
    for (let j = i + 1; j < 95; j += 1) {
      const bx = starPos[j * 3];
      const by = starPos[j * 3 + 1];
      const bz = starPos[j * 3 + 2];
      const d2 = (ax - bx) ** 2 + (ay - by) ** 2 + (az - bz) ** 2;
      if (d2 < 3.6) {
        lineVerts.push(ax, ay, az, bx, by, bz);
      }
    }
  }
  const constGeo = new THREE.BufferGeometry();
  constGeo.setAttribute("position", new THREE.Float32BufferAttribute(lineVerts, 3));
  const constMat = new THREE.LineBasicMaterial({
    color: 0x818cf8,
    transparent: true,
    opacity: 0.08,
  });
  const constellation = new THREE.LineSegments(constGeo, constMat);
  rootGroup.add(constellation);

  // --- Orbiting Live Payment Packets (12 luminous data packets along rings) ---
  const packets = [];
  const packetGeo = new THREE.SphereGeometry(0.068, 12, 12);
  for (let i = 0; i < 12; i += 1) {
    const ringIdx = i % rings.length;
    const isCyan = i % 3 === 1;
    const mat = new THREE.MeshBasicMaterial({
      color: isCyan ? 0x38bdf8 : 0x34d399,
      transparent: true,
      opacity: 0.92,
    });
    const mesh = new THREE.Mesh(packetGeo, mat);

    const spriteMat = new THREE.SpriteMaterial({
      map: glowTex,
      color: isCyan ? 0x38bdf8 : 0x34d399,
      transparent: true,
      opacity: 0.78,
      blending: THREE.AdditiveBlending,
      depthWrite: false,
    });
    const halo = new THREE.Sprite(spriteMat);
    halo.scale.set(0.52, 0.52, 1);
    mesh.add(halo);

    rings[ringIdx].grp.add(mesh);
    packets.push({
      mesh,
      ringRadius: ringConfigs[ringIdx].radius,
      angle: (i / 12) * Math.PI * 2 + ringIdx * 0.9,
      speed: (0.42 + (i % 4) * 0.12) * (ringIdx === 1 ? -1 : 1),
    });
  }

  // --- Signature Dropped-Reply Recovery Packet (Amber drop -> Arc back to Vault -> Emerald) ---
  const dropMat = new THREE.MeshBasicMaterial({ color: 0xfbbf24 });
  const dropPacket = new THREE.Mesh(new THREE.SphereGeometry(0.095, 16, 16), dropMat);
  const dropHaloMat = new THREE.SpriteMaterial({
    map: amberGlowTex,
    color: 0xfbbf24,
    transparent: true,
    opacity: 0.9,
    blending: THREE.AdditiveBlending,
    depthWrite: false,
  });
  const dropHalo = new THREE.Sprite(dropHaloMat);
  dropHalo.scale.set(0.85, 0.85, 1);
  dropPacket.add(dropHalo);
  rootGroup.add(dropPacket);

  // Recovery arc trail for dropped packet
  const trailCount = 26;
  const trailPositions = new Float32Array(trailCount * 3);
  const trailGeo = new THREE.BufferGeometry();
  trailGeo.setAttribute("position", new THREE.BufferAttribute(trailPositions, 3));
  const trailMat = new THREE.LineBasicMaterial({
    color: 0xfbbf24,
    transparent: true,
    opacity: 0.55,
  });
  const dropTrail = new THREE.Line(trailGeo, trailMat);
  rootGroup.add(dropTrail);

  // Interactive pointer state & live stage coupling
  const pointer = { x: 0, y: 0, tx: 0, ty: 0 };
  let stageMode = "idle"; // idle | scanning | recovered
  let modeBoostUntil = 0;

  window.addEventListener("encore:stage-state", (ev) => {
    const next = ev.detail?.state;
    if (next === "scanning" || next === "recovered" || next === "idle") {
      stageMode = next;
      if (next === "recovered") {
        modeBoostUntil = performance.now() + 3600;
      }
    } else if (next === "error") {
      stageMode = "idle";
    }
  });

  heroSection.addEventListener(
    "pointermove",
    (e) => {
      const rect = heroSection.getBoundingClientRect();
      if (rect.width <= 0 || rect.height <= 0) return;
      pointer.tx = ((e.clientX - rect.left) / rect.width - 0.5) * 2;
      pointer.ty = ((e.clientY - rect.top) / rect.height - 0.5) * 2;
    },
    { passive: true },
  );

  heroSection.addEventListener(
    "pointerleave",
    () => {
      pointer.tx = 0;
      pointer.ty = 0;
    },
    { passive: true },
  );

  function resize() {
    const w = heroSection.clientWidth;
    const h = heroSection.clientHeight;
    if (w <= 0 || h <= 0) return;
    camera.aspect = w / h;
    camera.updateProjectionMatrix();
    renderer.setSize(w, h, false);
  }

  resize();
  const ro = new ResizeObserver(resize);
  ro.observe(heroSection);

  let isVisible = true;
  let rafId = null;
  let startBenchLoop = null;
  let dropCyclePhase = 0;
  const clock = new THREE.Clock();

  function renderFrame() {
    if (!isVisible) {
      rafId = null;
      return;
    }
    if (!REDUCED_MOTION) {
      rafId = requestAnimationFrame(renderFrame);
    } else {
      rafId = null;
    }

    const dt = REDUCED_MOTION ? 0 : Math.min(clock.getDelta(), 0.05);
    const t = REDUCED_MOTION ? 0 : clock.elapsedTime;
    const nowMs = performance.now();

    const isScanning = stageMode === "scanning";
    const isRecoveredBoost = stageMode === "recovered" && nowMs < modeBoostUntil;
    const speedMult = REDUCED_MOTION ? 0 : isScanning ? 2.4 : isRecoveredBoost ? 1.55 : 1.0;

    // Smooth camera parallax
    pointer.x = lerp(pointer.x, pointer.tx, 0.055);
    pointer.y = lerp(pointer.y, pointer.ty, 0.055);
    camera.position.x = lerp(camera.position.x, pointer.x * 1.15 + Math.sin(t * 0.25) * 0.25, 0.06);
    camera.position.y = lerp(
      camera.position.y,
      0.75 - pointer.y * 0.6 + Math.cos(t * 0.2) * 0.15,
      0.06,
    );
    camera.lookAt(0, -0.05, -0.8);

    // Vault rotation & color energy
    outerWire.rotation.y += dt * 0.22 * speedMult;
    outerWire.rotation.x += dt * 0.09 * speedMult;
    innerWire.rotation.y -= dt * 0.36 * speedMult;
    innerWire.rotation.z += dt * 0.18 * speedMult;
    coreMesh.rotation.y = outerWire.rotation.y;

    const targetVaultColor = isScanning ? 0xfbbf24 : 0x34d399;
    outerWireMat.color.lerp(new THREE.Color(targetVaultColor), 0.08);
    coreMeshMat.color.lerp(new THREE.Color(targetVaultColor), 0.08);
    outerWireMat.opacity = isScanning
      ? 0.34 + Math.sin(t * 6) * 0.08
      : isRecoveredBoost
        ? 0.42
        : 0.22;

    // Ring precession
    for (const r of rings) {
      r.grp.rotation.z += dt * r.cfg.speed * speedMult;
    }

    // Starfield subtle drift
    starField.rotation.y += dt * 0.032 * speedMult;
    constellation.rotation.y = starField.rotation.y;

    // Orbiting normal packets
    for (const p of packets) {
      p.angle += dt * p.speed * speedMult;
      p.mesh.position.set(
        Math.cos(p.angle) * p.ringRadius,
        Math.sin(p.angle) * p.ringRadius,
        0,
      );
    }

    // Dropped-reply recovery packet loop (continuous phase accumulation avoids teleport on speed toggle)
    dropCyclePhase = (dropCyclePhase + dt * (isScanning ? 1.45 : 0.92)) % 5.4;
    const cycle = dropCyclePhase;
    let px = 0;
    let py = 0;
    let pz = 0;
    if (cycle < 1.8) {
      // Phase 1: Traveling outward on outer orbital lane, then detaching ("dropped reply")
      const u = cycle / 1.8;
      const ang = u * 1.45 - 0.6;
      const rad = lerp(4.15, 6.2, u * u);
      px = Math.cos(ang) * rad;
      py = Math.sin(ang) * 1.4 + u * 0.6;
      pz = Math.sin(ang) * 2.1;
      dropMat.color.setHex(0xfbbf24);
      dropHaloMat.color.setHex(0xfbbf24);
      trailMat.color.setHex(0xfbbf24);
      dropPacket.visible = true;
    } else if (cycle < 3.6) {
      // Phase 2: Pure RPC recovery arcs the amber packet smoothly back into the vault
      const u = (cycle - 1.8) / 1.8;
      const ease = u * u * (3 - 2 * u);
      const startX = Math.cos(0.85) * 6.2;
      const startY = Math.sin(0.85) * 1.4 + 0.6;
      const startZ = Math.sin(0.85) * 2.1;
      const ctrlX = 1.6;
      const ctrlY = 2.75;
      const ctrlZ = 2.4;
      const inv = 1 - ease;
      px = inv * inv * startX + 2 * inv * ease * ctrlX;
      py = inv * inv * startY + 2 * inv * ease * ctrlY;
      pz = inv * inv * startZ + 2 * inv * ease * ctrlZ;

      const mixCol = new THREE.Color(0xfbbf24).lerp(new THREE.Color(0x34d399), ease);
      dropMat.color.copy(mixCol);
      dropHaloMat.color.copy(mixCol);
      trailMat.color.copy(mixCol);
      dropPacket.visible = true;
    } else {
      // Phase 3: Delivered & harmonic pulse radiates outward from vault
      const u = (cycle - 3.6) / 1.8;
      const pulseScale = 1 + u * 3.4;
      pulseRing.scale.set(pulseScale, pulseScale, 1);
      pulseMat.opacity = Math.max(0, (1 - u) * (isScanning ? 0.55 : 0.36));
      pulseMat.color.setHex(isScanning ? 0xfbbf24 : 0x34d399);
      px = 0;
      py = 0;
      pz = 0;
      dropPacket.visible = false;
    }

    if (cycle < 3.6) {
      pulseMat.opacity = isScanning ? 0.16 + Math.sin(t * 7) * 0.08 : 0;
      pulseRing.scale.setScalar(1.25 + Math.sin(t * 5) * 0.15);
    }

    dropPacket.position.set(px, py, pz);

    // Shift trail history
    for (let i = trailCount - 1; i > 0; i -= 1) {
      trailPositions[i * 3] = trailPositions[(i - 1) * 3];
      trailPositions[i * 3 + 1] = trailPositions[(i - 1) * 3 + 1];
      trailPositions[i * 3 + 2] = trailPositions[(i - 1) * 3 + 2];
    }
    trailPositions[0] = px;
    trailPositions[1] = py;
    trailPositions[2] = pz;
    trailGeo.attributes.position.needsUpdate = true;
    trailMat.opacity = cycle < 3.6 ? 0.45 : Math.max(0, 0.45 - ((cycle - 3.6) / 1.0) * 0.45);

    renderer.render(scene, camera);
  }

  const io = new IntersectionObserver(
    (entries) => {
      const vis = entries[0]?.isIntersecting ?? true;
      isVisible = vis;
      if (vis && rafId === null) {
        clock.getDelta();
        rafId = requestAnimationFrame(renderFrame);
      }
    },
    { threshold: 0.02 },
  );
  io.observe(heroSection);

  rafId = requestAnimationFrame(renderFrame);
}

/* ============================================================================
   3. INTERACTIVE 3D THREE.JS 20-TRIAL LIVE TESTNET BENCHMARK TELEMETRY DECK
   ============================================================================ */

function initBenchmarkThreeDeck() {
  const stageWrap = document.getElementById("landing-bench-3d-wrap");
  const canvas = document.getElementById("landing-bench-3d-canvas");
  const svgHost = document.getElementById("landing-bench-chart");
  const tooltipEl = document.getElementById("bench-3d-tooltip");
  const restartPinEl = document.getElementById("bench-3d-restart-pin");
  const telemetryBar = document.getElementById("bench-telemetry-bar");
  const replayBtn = document.getElementById("bench-replay-btn");
  const orbitBtn = document.getElementById("bench-orbit-btn");
  const modeBtns = document.querySelectorAll("[data-bench-mode]");

  if (!stageWrap || !canvas || !svgHost) return;

  const webglOk = supportsWebGL();
  if (!webglOk) {
    // Graceful fallback: keep 2D SVG visible, hide 3D stage controls
    stageWrap.hidden = true;
    svgHost.hidden = false;
    if (replayBtn) replayBtn.hidden = true;
    if (orbitBtn) orbitBtn.hidden = true;
    modeBtns.forEach((b) => {
      b.hidden = true;
    });
    return;
  }

  let currentMode = "3d";
  let autoOrbit = !REDUCED_MOTION;
  let trialsData = [];
  let benchBuilt = false;
  let renderer = null;
  let scene = null;
  let camera = null;
  let barEntries = [];
  let restartBarEntry = null;
  let scanBeam = null;
  let scanParticles = null;
  let scanParticleVelocities = [];
  let waveStartTime = 0;
  let hoveredIdx = -1;
  let activeScanIdx = -1;
  let isVisible = true;
  let rafId = null;
  let startBenchLoop = null;

  // Camera orbit control state
  const camState = {
    yaw: 0,
    targetYaw: 0,
    pitch: 0.19,
    targetPitch: 0.19,
    dragging: false,
    pointerId: null,
    lastX: 0,
    lastY: 0,
  };

  const raycaster = new THREE.Raycaster();
  const pointerNdc = new THREE.Vector2(-99, -99);
  const projVec = new THREE.Vector3();

  function setMode(mode) {
    currentMode = mode;
    const is3d = mode === "3d";
    const show3d = is3d && benchBuilt;
    stageWrap.hidden = !show3d;
    svgHost.hidden = show3d;
    modeBtns.forEach((btn) => {
      const active = btn.getAttribute("data-bench-mode") === mode;
      btn.classList.toggle("is-active", active);
      btn.setAttribute("aria-pressed", String(active));
    });
    if (show3d) {
      resizeRenderer();
      triggerWaveReplay();
      if (startBenchLoop) startBenchLoop();
    }
  }

  modeBtns.forEach((btn) => {
    btn.addEventListener("click", () => {
      const mode = btn.getAttribute("data-bench-mode");
      if (mode === "3d" || mode === "2d") setMode(mode);
    });
  });

  if (orbitBtn) {
    orbitBtn.classList.toggle("is-active", autoOrbit);
    orbitBtn.setAttribute("aria-pressed", String(autoOrbit));
    orbitBtn.addEventListener("click", () => {
      autoOrbit = !autoOrbit;
      orbitBtn.classList.toggle("is-active", autoOrbit);
      orbitBtn.setAttribute("aria-pressed", String(autoOrbit));
      if (!autoOrbit) {
        camState.targetYaw = 0;
        camState.targetPitch = 0.19;
      }
    });
  }

  function updateTelemetryBar(trial, idx, sourceLabel) {
    if (!telemetryBar || !trial) return;
    const numEl = document.getElementById("bt-trial-num");
    const msEl = document.getElementById("bt-trial-ms");
    const ledgerEl = document.getElementById("bt-trial-ledger");
    const txEl = document.getElementById("bt-trial-tx");
    const badgeEl = document.getElementById("bt-trial-badge");
    const linkEl = document.getElementById("bt-trial-link");

    const trialNum = trial.trial ?? idx + 1;
    const ms = safeMs(trial.recovery_ms);
    const passed = trial.passed !== false;
    const isRestart = Boolean(trial.restart_triggered);
    const negLocked = trial.negative_control_locked === true || trial.negative_control?.strictly_locked === true || trial.negative_control?.claim_http_status === 409;
    const txHash = typeof trial.settled_tx_hash === "string" ? trial.settled_tx_hash.trim() : "";

    if (numEl) numEl.textContent = `TRIAL #${trialNum}`;
    if (msEl) {
      msEl.textContent = `${formatMs(ms)} (${(ms / 1000).toFixed(2)}s)`;
      msEl.classList.toggle("is-amber", passed && isRestart);
    }
    if (ledgerEl) ledgerEl.textContent = `Ledger ${trial.settled_ledger ?? "—"}`;
    if (txEl) txEl.textContent = txHash ? `tx ${shortHash(txHash, 8, 6)}` : "tx —";

    if (badgeEl) {
      if (!passed) {
        badgeEl.textContent = "✕ RECOVERY FAILED";
        badgeEl.className = "pill-badge is-rose";
      } else if (isRestart) {
        badgeEl.textContent = "★ MID-FLIGHT RESTART SURVIVED";
        badgeEl.className = "pill-badge is-amber";
      } else if (negLocked) {
        badgeEl.textContent = "✓ RECOVERED · ORDER B 409 LOCKED";
        badgeEl.className = "pill-badge is-emerald";
      } else {
        badgeEl.textContent =
          sourceLabel === "hover" ? "✓ INSPECTING TRIAL" : "✓ PURE PUBLIC RPC RECOVERED";
        badgeEl.className = "pill-badge is-emerald";
      }
    }

    if (linkEl) {
      if (TX_HASH_RE.test(txHash)) {
        linkEl.href = `https://stellar.expert/explorer/testnet/tx/${txHash}`;
        linkEl.hidden = false;
      } else {
        linkEl.hidden = true;
      }
    }
  }

  function triggerWaveReplay() {
    waveStartTime = performance.now();
    if (Motion && typeof Motion.animate === "function" && replayBtn && !REDUCED_MOTION) {
      Motion.animate(replayBtn, { transform: ["scale(0.94)", "scale(1)"] }, { duration: 0.25 });
    }
  }

  if (replayBtn) {
    replayBtn.addEventListener("click", () => {
      if (currentMode !== "3d") setMode("3d");
      triggerWaveReplay();
    });
  }

  function resizeRenderer() {
    if (!renderer || !camera) return;
    const w = stageWrap.clientWidth;
    const h = stageWrap.clientHeight;
    if (w <= 0 || h <= 0) return;
    camera.aspect = w / h;
    camera.updateProjectionMatrix();
    renderer.setSize(w, h, false);
  }

  function buildScene(trials) {
    if (!Array.isArray(trials) || trials.length === 0) return;
    const validTrials = trials.filter((t) => t && typeof t === "object");
    if (validTrials.length === 0) return;
    trialsData = validTrials;

    try {
      renderer = new THREE.WebGLRenderer({
        canvas,
        antialias: true,
        alpha: true,
        powerPreference: "high-performance",
      });
    } catch {
      setMode("2d");
      return;
    }

    renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
    renderer.setClearColor(0x000000, 0);

    scene = new THREE.Scene();
    scene.fog = new THREE.FogExp2(0x09090b, 0.022);

    camera = new THREE.PerspectiveCamera(34, 1, 0.1, 100);
    camera.position.set(0, 3.6, 15.6);
    camera.lookAt(0, 2.35, 0);

    // Lighting — sleek dark architectural studio lighting
    const ambient = new THREE.AmbientLight(0xd4d4d8, 0.72);
    scene.add(ambient);

    const keyLight = new THREE.DirectionalLight(0xffffff, 1.15);
    keyLight.position.set(8, 16, 12);
    scene.add(keyLight);

    const rimEmerald = new THREE.PointLight(0x34d399, 2.2, 28);
    rimEmerald.position.set(-10, 6, 8);
    scene.add(rimEmerald);

    const rimAmber = new THREE.PointLight(0xfbbf24, 1.8, 18);
    rimAmber.position.set(0, 4.5, 6);
    scene.add(rimAmber);

    const rimIndigo = new THREE.PointLight(0x818cf8, 1.8, 28);
    rimIndigo.position.set(11, 7, -6);
    scene.add(rimIndigo);

    const count = trialsData.length;
    const spacing = 0.88;
    const totalW = (count - 1) * spacing;
    const startX = -totalW / 2;

    const maxTrialMs = trialsData.reduce((acc, t) => Math.max(acc, safeMs(t.recovery_ms)), 0);
    // Honest 15s active visual scale (2x headroom below the 30s recovery SLA) so bars fill the deck cleanly
    const SCALE_MAX_MS = 15000;
    const yScaleMaxMs = Math.max(SCALE_MAX_MS, Math.ceil((maxTrialMs + 1000) / 2500) * 2500);
    const maxHeightUnits = 5.6;
    const slaHeightUnits = (SCALE_MAX_MS / yScaleMaxMs) * maxHeightUnits;

    // --- Perspective Floor Grid ---
    const floorGroup = new THREE.Group();
    scene.add(floorGroup);

    const floorGeo = new THREE.PlaneGeometry(totalW + 5.2, 6.2);
    const floorMat = new THREE.MeshStandardMaterial({
      color: 0x0d0d11,
      roughness: 0.85,
      metalness: 0.15,
      transparent: true,
      opacity: 0.9,
    });
    const floor = new THREE.Mesh(floorGeo, floorMat);
    floor.rotation.x = -Math.PI / 2;
    floor.position.set(0, -0.02, 0);
    floorGroup.add(floor);

    // Crisp hairline grid lines on floor
    const gridVerts = [];
    const halfW = totalW / 2 + 2.2;
    for (let z = -2.4; z <= 2.41; z += 0.8) {
      gridVerts.push(-halfW, 0, z, halfW, 0, z);
    }
    for (let i = 0; i < count; i += 1) {
      const x = startX + i * spacing;
      gridVerts.push(x, 0, -2.4, x, 0, 2.4);
    }
    const floorGridGeo = new THREE.BufferGeometry();
    floorGridGeo.setAttribute("position", new THREE.Float32BufferAttribute(gridVerts, 3));
    const floorGrid = new THREE.LineSegments(
      floorGridGeo,
      new THREE.LineBasicMaterial({ color: 0xffffff, transparent: true, opacity: 0.065 }),
    );
    floorGroup.add(floorGrid);

    // --- Backplane Reference Lines (5s, 10s, 15s, 30s SLA Ceiling) ---
    const refLevels = [
      { frac: 0.25, opacity: 0.07, color: 0xffffff },
      { frac: 0.5, opacity: 0.09, color: 0xffffff },
      { frac: 0.75, opacity: 0.07, color: 0xffffff },
    ];
    for (const lv of refLevels) {
      const y = lv.frac * maxHeightUnits;
      const g = new THREE.BufferGeometry().setFromPoints([
        new THREE.Vector3(-halfW, y, -1.6),
        new THREE.Vector3(halfW, y, -1.6),
      ]);
      scene.add(
        new THREE.Line(
          g,
          new THREE.LineBasicMaterial({
            color: lv.color,
            transparent: true,
            opacity: lv.opacity,
          }),
        ),
      );
    }

    // Translucent 30s SLA ceiling plane + crisp dashed front edge
    const slaPlaneGeo = new THREE.PlaneGeometry(totalW + 2.6, 2.6);
    const slaPlaneMat = new THREE.MeshBasicMaterial({
      color: 0x38bdf8,
      transparent: true,
      opacity: 0.032,
      side: THREE.DoubleSide,
      depthWrite: false,
    });
    const slaPlane = new THREE.Mesh(slaPlaneGeo, slaPlaneMat);
    slaPlane.rotation.x = -Math.PI / 2;
    slaPlane.position.set(0, slaHeightUnits, -0.3);
    scene.add(slaPlane);

    const slaEdgeGeo = new THREE.BufferGeometry().setFromPoints([
      new THREE.Vector3(-totalW / 2 - 1.3, slaHeightUnits, 1.0),
      new THREE.Vector3(totalW / 2 + 1.3, slaHeightUnits, 1.0),
    ]);
    const slaEdgeMat = new THREE.LineDashedMaterial({
      color: 0xa1a1aa,
      dashSize: 0.28,
      gapSize: 0.2,
      transparent: true,
      opacity: 0.45,
    });
    const slaEdge = new THREE.Line(slaEdgeGeo, slaEdgeMat);
    slaEdge.computeLineDistances();
    scene.add(slaEdge);

    // --- 20 Extruded 3D Glass-Neon Columns ---
    const barW = 0.5;
    const barD = 0.5;
    const unitBoxGeo = new THREE.BoxGeometry(barW, 1, barD);
    const unitEdgesGeo = new THREE.EdgesGeometry(unitBoxGeo);
    const capGeo = new THREE.BoxGeometry(barW + 0.02, 0.06, barD + 0.02);
    const baseGeo = new THREE.PlaneGeometry(barW + 0.22, barD + 0.22);

    barEntries = [];
    restartBarEntry = null;

    trialsData.forEach((t, idx) => {
      const ms = safeMs(t.recovery_ms);
      const isRestart = Boolean(t.restart_triggered);
      const passed = t.passed !== false;
      const linearH = (ms / yScaleMaxMs) * maxHeightUnits;
      const targetH = clamp(Math.max(0.24, linearH), 0.24, maxHeightUnits);

      const x = startX + idx * spacing;
      const negLocked = t.negative_control_locked === true || t.negative_control?.strictly_locked === true || t.negative_control?.claim_http_status === 409;
      const primaryHex = !passed ? 0xfb7185 : isRestart || negLocked ? 0xfbbf24 : 0x34d399;
      const emissiveHex = !passed ? 0x9f1239 : isRestart ? 0xd97706 : 0x059669;

      const group = new THREE.Group();
      group.position.set(x, 0, 0);

      const bodyMat = new THREE.MeshStandardMaterial({
        color: primaryHex,
        emissive: emissiveHex,
        emissiveIntensity: isRestart ? 0.62 : 0.34,
        roughness: 0.22,
        metalness: 0.28,
        transparent: true,
        opacity: isRestart ? 0.94 : 0.84,
      });
      const bodyMesh = new THREE.Mesh(unitBoxGeo, bodyMat);
      bodyMesh.userData = { trialIdx: idx };
      group.add(bodyMesh);

      const edgeMat = new THREE.LineBasicMaterial({
        color: isRestart ? 0xfde68a : 0x6ee7b7,
        transparent: true,
        opacity: isRestart ? 0.7 : 0.35,
      });
      const edgeMesh = new THREE.LineSegments(unitEdgesGeo, edgeMat);
      group.add(edgeMesh);

      const capMat = new THREE.MeshBasicMaterial({
        color: isRestart ? 0xfef08a : 0xa7f3d0,
        transparent: true,
        opacity: 0.92,
      });
      const capMesh = new THREE.Mesh(capGeo, capMat);
      group.add(capMesh);

      // Subtle glowing base pad
      const padMat = new THREE.MeshBasicMaterial({
        color: primaryHex,
        transparent: true,
        opacity: isRestart ? 0.32 : 0.14,
        side: THREE.DoubleSide,
        depthWrite: false,
      });
      const padMesh = new THREE.Mesh(baseGeo, padMat);
      padMesh.rotation.x = -Math.PI / 2;
      padMesh.position.y = 0.005;
      group.add(padMesh);

      // Pulsing halo ring around Trial #10 (Restart Survived)
      let haloRing = null;
      if (isRestart) {
        const hGeo = new THREE.RingGeometry(0.46, 0.56, 32);
        const hMat = new THREE.MeshBasicMaterial({
          color: 0xfbbf24,
          transparent: true,
          opacity: 0.72,
          side: THREE.DoubleSide,
          blending: THREE.AdditiveBlending,
          depthWrite: false,
        });
        haloRing = new THREE.Mesh(hGeo, hMat);
        haloRing.rotation.x = -Math.PI / 2;
        haloRing.position.y = 0.02;
        group.add(haloRing);
      }

      scene.add(group);

      const entry = {
        idx,
        trial: t,
        x,
        targetH,
        currentH: REDUCED_MOTION ? targetH : 0.02,
        isRestart,
        group,
        bodyMesh,
        bodyMat,
        edgeMesh,
        edgeMat,
        capMesh,
        capMat,
        padMat,
        haloRing,
        baseEmissive: isRestart ? 0.62 : 0.34,
        highlight: 0,
      };
      barEntries.push(entry);
      if (isRestart) restartBarEntry = entry;
    });

    // --- Live Telemetry Scanner Plane + Sliding Floor Spotlight Ring ---
    const beamGeo = new THREE.PlaneGeometry(0.14, maxHeightUnits + 0.5);
    const beamMat = new THREE.MeshBasicMaterial({
      color: 0x34d399,
      transparent: true,
      opacity: 0.48,
      side: THREE.DoubleSide,
      blending: THREE.AdditiveBlending,
      depthWrite: false,
    });
    scanBeam = new THREE.Mesh(beamGeo, beamMat);
    scanBeam.position.set(startX, (maxHeightUnits + 0.5) / 2, 0.52);
    scene.add(scanBeam);

    // Gliding floor ring & point light that track the active candle (#1 -> #20)
    const activeFloorRingGeo = new THREE.RingGeometry(0.42, 0.56, 36);
    const activeFloorRingMat = new THREE.MeshBasicMaterial({
      color: 0x34d399,
      transparent: true,
      opacity: 0.85,
      side: THREE.DoubleSide,
      blending: THREE.AdditiveBlending,
      depthWrite: false,
    });
    const activeFloorRing = new THREE.Mesh(activeFloorRingGeo, activeFloorRingMat);
    activeFloorRing.rotation.x = -Math.PI / 2;
    activeFloorRing.position.set(startX, 0.03, 0);
    scene.add(activeFloorRing);

    const activeCandleLight = new THREE.PointLight(0x34d399, 3.2, 7.5);
    activeCandleLight.position.set(startX, 2.2, 1.4);
    scene.add(activeCandleLight);

    let pinScreenX = null;
    let pinScreenY = null;
    let lastPinIdx = -1;

    // Rising ambient data sparks above bars
    const sparkCount = 48;
    const sparkPositions = new Float32Array(sparkCount * 3);
    scanParticleVelocities = [];
    for (let i = 0; i < sparkCount; i += 1) {
      const b = barEntries[i % barEntries.length];
      sparkPositions[i * 3] = b.x + (Math.random() - 0.5) * 0.45;
      sparkPositions[i * 3 + 1] = Math.random() * maxHeightUnits;
      sparkPositions[i * 3 + 2] = (Math.random() - 0.5) * 0.45;
      scanParticleVelocities.push(0.35 + Math.random() * 0.65);
    }
    const sparkGeo = new THREE.BufferGeometry();
    sparkGeo.setAttribute("position", new THREE.BufferAttribute(sparkPositions, 3));
    const sparkTex = createSoftGlowTexture("rgba(255,255,255,1)", "rgba(52,211,153,0.55)");
    const sparkMat = new THREE.PointsMaterial({
      size: 0.16,
      map: sparkTex,
      color: 0x6ee7b7,
      transparent: true,
      opacity: 0.55,
      blending: THREE.AdditiveBlending,
      depthWrite: false,
    });
    scanParticles = new THREE.Points(sparkGeo, sparkMat);
    scene.add(scanParticles);

    // Pointer hover + drag orbit (tracks active pointerId & clears on pointercancel)
    stageWrap.addEventListener("pointerdown", (e) => {
      camState.dragging = true;
      camState.pointerId = e.pointerId;
      camState.lastX = e.clientX;
      camState.lastY = e.clientY;
    });

    const endDrag = (e) => {
      if (camState.pointerId === null || e.pointerId === camState.pointerId) {
        camState.dragging = false;
        camState.pointerId = null;
      }
    };
    window.addEventListener("pointerup", endDrag);
    window.addEventListener("pointercancel", endDrag);

    stageWrap.addEventListener(
      "pointermove",
      (e) => {
        const rect = canvas.getBoundingClientRect();
        if (rect.width <= 0 || rect.height <= 0) return;

        pointerNdc.x = ((e.clientX - rect.left) / rect.width) * 2 - 1;
        pointerNdc.y = -((e.clientY - rect.top) / rect.height) * 2 + 1;

        if (camState.dragging && e.pointerId === camState.pointerId) {
          const dx = e.clientX - camState.lastX;
          const dy = e.clientY - camState.lastY;
          camState.lastX = e.clientX;
          camState.lastY = e.clientY;
          camState.targetYaw = clamp(camState.targetYaw - dx * 0.005, -0.52, 0.52);
          camState.targetPitch = clamp(camState.targetPitch + dy * 0.0035, 0.12, 0.48);
        }
      },
      { passive: true },
    );

    stageWrap.addEventListener("pointerleave", () => {
      pointerNdc.set(-99, -99);
      const wasHovering = hoveredIdx >= 0;
      hoveredIdx = -1;
      if (tooltipEl) tooltipEl.hidden = true;
      if (wasHovering && activeScanIdx >= 0 && barEntries[activeScanIdx]) {
        updateTelemetryBar(barEntries[activeScanIdx].trial, activeScanIdx, "scan");
      }
    });

    // Click bar to focus telemetry
    canvas.addEventListener("click", () => {
      if (hoveredIdx >= 0 && barEntries[hoveredIdx]) {
        const t = barEntries[hoveredIdx].trial;
        updateTelemetryBar(t, hoveredIdx, "hover");
      }
    });

    // Default telemetry & activeScanIdx highlight to Trial #10 (keeps pin & bar synced under reduced-motion)
    const defaultEntry = restartBarEntry || barEntries[0];
    if (defaultEntry) {
      activeScanIdx = defaultEntry.idx;
      updateTelemetryBar(defaultEntry.trial, defaultEntry.idx, "scan");
    }

    benchBuilt = true;
    // Preserve reader's chosen mode (defaults to "3d" unless they clicked "2D" before manifest loaded)
    setMode(currentMode);
    resizeRenderer();

    const ro = new ResizeObserver(resizeRenderer);
    ro.observe(stageWrap);

    const clock = new THREE.Clock();
    const hitMeshes = barEntries.map((b) => b.bodyMesh);

    function animateBench() {
      if (!isVisible || currentMode !== "3d") {
        rafId = null;
        return;
      }
      if (!REDUCED_MOTION) {
        rafId = requestAnimationFrame(animateBench);
      } else {
        rafId = null;
      }

      const dt = Math.min(clock.getDelta(), 0.05);
      const t = clock.elapsedTime;
      const elapsedWave = (performance.now() - waveStartTime) / 1000;

      // Camera orbit + gentle auto-drift
      const idleYaw = autoOrbit && !camState.dragging ? Math.sin(t * 0.34) * 0.24 : 0;
      const desiredYaw = camState.dragging ? camState.targetYaw : camState.targetYaw * 0.96 + idleYaw;
      if (!camState.dragging) {
        camState.targetYaw *= 0.985;
      }
      camState.yaw = lerp(camState.yaw, desiredYaw, 0.06);
      camState.pitch = lerp(camState.pitch, camState.targetPitch, 0.06);

      const baseRadius =
        camera.aspect < 2.25 ? 15.6 * (2.25 / Math.max(camera.aspect, 1.05)) : 15.6;
      camera.position.x = Math.sin(camState.yaw) * baseRadius;
      camera.position.z = Math.cos(camState.yaw) * baseRadius;
      camera.position.y = 1.65 + Math.sin(camState.pitch) * (baseRadius * 0.48);
      camera.lookAt(0, 2.35, 0);

      // Raycast hover
      raycaster.setFromCamera(pointerNdc, camera);
      const hits = raycaster.intersectObjects(hitMeshes, false);
      const nextHover = hits.length > 0 ? hits[0].object.userData.trialIdx : -1;
      if (nextHover !== hoveredIdx) {
        const prevHover = hoveredIdx;
        hoveredIdx = nextHover;
        canvas.style.cursor = hoveredIdx >= 0 ? "pointer" : "grab";
        if (hoveredIdx >= 0 && barEntries[hoveredIdx]) {
          updateTelemetryBar(barEntries[hoveredIdx].trial, hoveredIdx, "hover");
        } else if (prevHover >= 0 && activeScanIdx >= 0 && barEntries[activeScanIdx]) {
          updateTelemetryBar(barEntries[activeScanIdx].trial, activeScanIdx, "scan");
        }
      }

      // Live scanner sweep across X (#1 -> #20 continuously)
      const scanPeriod = 11.0;
      const scanFrac = (t % scanPeriod) / scanPeriod;
      const scanX = lerp(startX - 0.35, -startX + 0.35, scanFrac);

      // Identify active scanned bar when not hovering
      let closestScanIdx = 0;
      let closestDist = Infinity;
      for (const b of barEntries) {
        const d = Math.abs(b.x - scanX);
        if (d < closestDist) {
          closestDist = d;
          closestScanIdx = b.idx;
        }
      }
      if (hoveredIdx < 0 && closestScanIdx !== activeScanIdx && !REDUCED_MOTION) {
        activeScanIdx = closestScanIdx;
        updateTelemetryBar(barEntries[closestScanIdx].trial, closestScanIdx, "scan");
      }

      const focusedIdx =
        hoveredIdx >= 0 ? hoveredIdx : activeScanIdx >= 0 ? activeScanIdx : 0;
      const focusedEntry = barEntries[focusedIdx] || barEntries[0];

      // Sync scanner beam, sliding floor spotlight ring, and active point light to focused candle
      const activeColorHex = focusedEntry?.isRestart ? 0xfbbf24 : 0x34d399;
      const targetFocusX = hoveredIdx >= 0 ? focusedEntry.x : scanX;
      if (scanBeam) {
        scanBeam.position.x = lerp(scanBeam.position.x, targetFocusX, 0.22);
        scanBeam.material.color.lerp(new THREE.Color(activeColorHex), 0.18);
        scanBeam.visible = !REDUCED_MOTION;
      }
      activeFloorRing.position.x = lerp(activeFloorRing.position.x, focusedEntry.x, 0.18);
      activeFloorRing.scale.setScalar(1.0 + Math.sin(t * 5.2) * 0.14);
      activeFloorRingMat.color.lerp(new THREE.Color(activeColorHex), 0.18);
      activeCandleLight.position.x = lerp(activeCandleLight.position.x, focusedEntry.x, 0.18);
      activeCandleLight.position.y = lerp(
        activeCandleLight.position.y,
        focusedEntry.currentH + 0.85,
        0.14,
      );
      activeCandleLight.color.lerp(new THREE.Color(activeColorHex), 0.18);

      // Update each 3D candle height, equalizer ripple, glow, and contrast
      for (const b of barEntries) {
        const barDelay = b.idx * 0.042;
        const waveProg = REDUCED_MOTION
          ? 1
          : clamp((elapsedWave - barDelay) / 0.68, 0, 1);
        const easedRise = waveProg >= 1 ? 1 : Math.max(0.02, easeOutBack(waveProg));

        // Continuous living wave + Gaussian proximity ripple around the live scanner
        const livingWave = REDUCED_MOTION
          ? 0
          : Math.sin(t * 2.5 - b.idx * 0.52) * 0.11;
        const distToFocus = Math.abs(b.x - (hoveredIdx >= 0 ? focusedEntry.x : scanX));
        const ripple = REDUCED_MOTION ? 0 : Math.exp(-(distToFocus * distToFocus) * 0.65);

        const isFocused = focusedIdx === b.idx;
        b.highlight = lerp(b.highlight, isFocused ? 1 : 0, 0.18);

        // Visible dynamic candle lift on focused bar & smooth neighbor ripple
        const activeLift = b.highlight * 0.52 + ripple * 0.28;
        const h = clamp(
          (b.targetH + activeLift + livingWave) * easedRise,
          0.16,
          maxHeightUnits - 0.12,
        );
        b.currentH = h;

        const radialScale = 1 + b.highlight * 0.28 + ripple * 0.08;
        b.bodyMesh.scale.set(radialScale, h, radialScale);
        b.bodyMesh.position.y = h / 2;

        b.edgeMesh.scale.copy(b.bodyMesh.scale);
        b.edgeMesh.position.y = h / 2;

        b.capMesh.scale.set(radialScale * 1.03, 1 + b.highlight * 1.1, radialScale * 1.03);
        b.capMesh.position.y = h + 0.04;

        // Crisp focus contrast: active candle blazes bright, idle candles stay calmer
        b.bodyMat.opacity = (b.isRestart ? 0.78 : 0.56) + b.highlight * 0.44 + ripple * 0.16;
        b.bodyMat.emissiveIntensity = b.baseEmissive * 0.75 + b.highlight * 1.55 + ripple * 0.45;
        b.edgeMat.opacity = (b.isRestart ? 0.55 : 0.22) + b.highlight * 0.78;
        b.capMat.opacity = 0.62 + b.highlight * 0.38;
        b.padMat.opacity = (b.isRestart ? 0.28 : 0.1) + b.highlight * 0.55;

        if (b.haloRing) {
          const pulse = 1 + ((t * 0.9) % 1) * 0.85;
          b.haloRing.scale.setScalar(pulse);
          b.haloRing.material.opacity = (1 - ((t * 0.9) % 1)) * 0.6;
        }
      }

      // Rise ambient data sparks (half spawn directly from the currently active candle!)
      if (scanParticles && !REDUCED_MOTION) {
        const pos = scanParticles.geometry.attributes.position;
        for (let i = 0; i < pos.count; i += 1) {
          let y = pos.getY(i) + scanParticleVelocities[i] * dt * 1.35;
          if (y > maxHeightUnits) {
            const sourceBar = i % 2 === 0 ? focusedEntry : barEntries[i % barEntries.length];
            pos.setX(i, sourceBar.x + (Math.random() - 0.5) * 0.42);
            pos.setZ(i, (Math.random() - 0.5) * 0.42);
            y = Math.max(0.2, sourceBar.currentH * 0.75);
          }
          pos.setY(i, y);
        }
        pos.needsUpdate = true;
        scanParticles.material.color.lerp(new THREE.Color(activeColorHex), 0.15);
      }

      // Gliding 3D-projected Active Candle Badge (follows Trial #1 -> #20 in sync with bottom bar!)
      if (restartPinEl && focusedEntry) {
        if (hoveredIdx >= 0) {
          restartPinEl.hidden = true;
        } else {
          projVec.set(focusedEntry.x, focusedEntry.currentH + 0.55, 0);
          projVec.project(camera);
          const w = stageWrap.clientWidth;
          const h = stageWrap.clientHeight;
          const targetSx = clamp((projVec.x * 0.5 + 0.5) * w, 92, w - 92);
          const targetSy = clamp((-projVec.y * 0.5 + 0.5) * h, 42, h - 22);
          pinScreenX = pinScreenX === null ? targetSx : lerp(pinScreenX, targetSx, 0.22);
          pinScreenY = pinScreenY === null ? targetSy : lerp(pinScreenY, targetSy, 0.22);

          if (lastPinIdx !== focusedEntry.idx) {
            lastPinIdx = focusedEntry.idx;
            const trialNum = focusedEntry.trial.trial ?? focusedEntry.idx + 1;
            const msTxt = formatMs(focusedEntry.trial.recovery_ms);
            if (focusedEntry.isRestart) {
              restartPinEl.textContent = `★ #${trialNum} · RESTART SURVIVED · ${msTxt}`;
              restartPinEl.classList.add("is-amber");
              restartPinEl.classList.remove("is-emerald");
            } else {
              restartPinEl.textContent = `● #${trialNum} · ${msTxt}`;
              restartPinEl.classList.add("is-emerald");
              restartPinEl.classList.remove("is-amber");
            }
          }

          restartPinEl.style.transform = `translate(-50%, -100%) translate(${pinScreenX.toFixed(1)}px, ${pinScreenY.toFixed(1)}px)`;
          restartPinEl.hidden = projVec.z > 1;
        }
      }

      // Project hover tooltip cleanly above hovered bar
      if (tooltipEl) {
        if (hoveredIdx >= 0 && barEntries[hoveredIdx]) {
          const b = barEntries[hoveredIdx];
          projVec.set(b.x, b.currentH + 0.36, 0);
          projVec.project(camera);
          const w = stageWrap.clientWidth;
          const h = stageWrap.clientHeight;
          const sx = clamp((projVec.x * 0.5 + 0.5) * w, 108, w - 108);
          const sy = clamp((-projVec.y * 0.5 + 0.5) * h, 52, h - 24);
          tooltipEl.style.transform = `translate(-50%, -100%) translate(${sx.toFixed(1)}px, ${sy.toFixed(1)}px)`;

          const ttTitle = tooltipEl.querySelector("[data-tt-title]");
          const ttVal = tooltipEl.querySelector("[data-tt-val]");
          const ttSub = tooltipEl.querySelector("[data-tt-sub]");
          const trialNum = b.trial.trial ?? b.idx + 1;
          if (ttTitle) {
            ttTitle.textContent = b.isRestart
              ? `Trial #${trialNum} · Restart Survived`
              : `Trial #${trialNum} · Live Testnet`;
          }
          if (ttVal) ttVal.textContent = formatMs(b.trial.recovery_ms);
          if (ttSub) {
            ttSub.textContent = `Ledger ${b.trial.settled_ledger ?? "—"} · ${shortHash(b.trial.settled_tx_hash, 6, 4)}`;
          }
          tooltipEl.hidden = false;
        } else {
          tooltipEl.hidden = true;
        }
      }

      renderer.render(scene, camera);
    }

    startBenchLoop = () => {
      if (isVisible && currentMode === "3d" && rafId === null) {
        clock.getDelta();
        rafId = requestAnimationFrame(animateBench);
      }
    };

    let waveTriggered = false;
    isVisible = false;
    const io = new IntersectionObserver(
      (entries) => {
        const vis = entries[0]?.isIntersecting ?? false;
        isVisible = vis;
        if (vis && currentMode === "3d") {
          if (!waveTriggered) {
            waveTriggered = true;
            waveStartTime = performance.now();
          }
          if (startBenchLoop) startBenchLoop();
        }
      },
      { threshold: 0.08 },
    );
    io.observe(stageWrap);

    // Render one immediate initial frame if already inside viewport on load
    const initRect = stageWrap.getBoundingClientRect();
    if (initRect.top < window.innerHeight && initRect.bottom > 0) {
      isVisible = true;
      waveTriggered = true;
      waveStartTime = performance.now();
      if (startBenchLoop) startBenchLoop();
    }
  }

  // Listen for trials loaded by app.js (or pick up cached trials if already loaded)
  window.addEventListener("encore:bench-data", (ev) => {
    const trials = ev.detail?.trials;
    if (!benchBuilt && Array.isArray(trials) && trials.length > 0) {
      buildScene(trials);
    }
  });

  if (Array.isArray(window.__ENCORE_BENCH_TRIALS__) && window.__ENCORE_BENCH_TRIALS__.length > 0) {
    buildScene(window.__ENCORE_BENCH_TRIALS__);
  }
}

/* ============================================================================
   4. HERO CURSOR-GUIDED 4-SCENE MOTION PLAYER & MANIFEST PROOF SYNC
   ============================================================================ */

function initStagePreviewLoop() {
  // Always sync dynamic median latency into Hero readout & full 64-char manifest proof
  const syncHeroAndManifest = (summary, manifest) => {
    const medianMs = summary?.recovery_latency?.median_ms;
    const statEl = document.getElementById("hero-median-stat");
    if (statEl && typeof medianMs === "number" && Number.isFinite(medianMs)) {
      statEl.textContent = `${(medianMs / 1000).toFixed(1)}s median`;
    }

    if (manifest && typeof manifest === "object") {
      const txHash =
        typeof manifest.order_a_reconcile?.outcome?.tx_hash === "string"
          ? manifest.order_a_reconcile.outcome.tx_hash.trim()
          : "";
      const ledger = manifest.order_a_reconcile?.outcome?.ledger;

      if (TX_HASH_RE.test(txHash)) {
        const fullTxEl = document.getElementById("landing-manifest-tx");
        if (fullTxEl) fullTxEl.textContent = txHash;

        const readyTxEl = document.getElementById("ready-a-tx");
        if (readyTxEl) readyTxEl.textContent = shortHash(txHash, 8, 8);

        const expEl = document.getElementById("landing-manifest-expert");
        if (expEl) expEl.href = `https://stellar.expert/explorer/testnet/tx/${txHash}`;
      }

      if (ledger !== undefined && ledger !== null && ledger !== "") {
        const ledgerStr = String(ledger);
        const manifestLedgerEl = document.getElementById("landing-manifest-ledger");
        if (manifestLedgerEl) manifestLedgerEl.textContent = ledgerStr;
        const readyLedgerEl = document.getElementById("ready-a-ledger");
        if (readyLedgerEl) readyLedgerEl.textContent = ledgerStr;
      }
    }
  };

  window.addEventListener("encore:bench-data", (ev) => {
    const { summary, manifest } = ev.detail || {};
    // Schedule in microtask so full 64-char hash persists after any synchronous listener updates
    queueMicrotask(() => syncHeroAndManifest(summary, manifest));
  });
  if (window.__ENCORE_BENCH_SUMMARY__) {
    syncHeroAndManifest(window.__ENCORE_BENCH_SUMMARY__, null);
  }

  const walkthrough = document.getElementById("stage-motion-walkthrough");
  const viewport = document.getElementById("stage-wt-viewport");
  const cursor = document.getElementById("stage-demo-cursor");
  const ripple = document.getElementById("stage-demo-ripple");
  const progressFill = document.getElementById("wt-progress-fill");
  const statusText = document.getElementById("hero-motion-status-text");
  const motionFrame = walkthrough ? walkthrough.closest(".hero-motion-frame") : null;

  if (!walkthrough || !viewport) return;

  const pills = Array.from(walkthrough.querySelectorAll(".wt-pill[data-wt-scene]"));
  const panels = Array.from(walkthrough.querySelectorAll(".wt-scene[data-wt-panel]"));
  if (pills.length === 0 || panels.length === 0) return;

  const scenes = [
    {
      id: 1,
      duration: 2800,
      rippleTone: "",
      viewportFx: "",
    },
    {
      id: 2,
      duration: 2800,
      rippleTone: "",
      viewportFx: "",
    },
    {
      id: 3,
      duration: 2700,
      rippleTone: "is-amber",
      viewportFx: "is-drop-flash",
    },
    {
      id: 4,
      duration: 3000,
      rippleTone: "",
      viewportFx: "is-unlock-burst",
    },
  ];

  let currentIdx = REDUCED_MOTION ? 3 : 0;
  let inViewport = true;
  let isHovered = false;
  let seqToken = 0;
  let pendingTimers = [];
  let cursorInitialized = false;

  function setStatusLabel(label) {
    if (statusText) statusText.textContent = label;
  }

  function scheduleTimer(fn, ms) {
    const id = window.setTimeout(fn, ms);
    pendingTimers.push(id);
    return id;
  }

  function clearScheduled() {
    for (const id of pendingTimers) {
      window.clearTimeout(id);
    }
    pendingTimers = [];
  }

  function clearPressedStates() {
    viewport.querySelectorAll(".is-pressed").forEach((node) => {
      node.classList.remove("is-pressed");
    });
    if (cursor) cursor.classList.remove("is-clicking");
  }

  function setSceneDOM(scene) {
    walkthrough.setAttribute("data-active-scene", String(scene.id));
    if (progressFill) {
      progressFill.style.width = `${(scene.id / scenes.length) * 100}%`;
    }
    pills.forEach((pill) => {
      const active = Number(pill.getAttribute("data-wt-scene")) === scene.id;
      pill.classList.toggle("is-active", active);
      pill.setAttribute("aria-selected", String(active));
    });
    panels.forEach((panel) => {
      const active = Number(panel.getAttribute("data-wt-panel")) === scene.id;
      panel.hidden = !active;
      panel.classList.toggle("is-active", active);
    });
    viewport.classList.remove("is-drop-flash", "is-unlock-burst");
  }

  function triggerReveal(scene) {
    const revealEl = viewport.querySelector(`[data-wt-reveal="${scene.id}"]`);
    if (revealEl) revealEl.classList.add("is-revealed");
    viewport.classList.remove("is-drop-flash", "is-unlock-burst");
    if (scene.viewportFx) viewport.classList.add(scene.viewportFx);
  }

  function playScene(idx, holdDurationOverride = null, forceAnimate = false) {
    clearScheduled();
    clearPressedStates();
    seqToken += 1;
    const myToken = seqToken;
    currentIdx = ((idx % scenes.length) + scenes.length) % scenes.length;
    const scene = scenes[currentIdx];

    setSceneDOM(scene);

    const revealEl = viewport.querySelector(`[data-wt-reveal="${scene.id}"]`);
    if (revealEl) {
      if (REDUCED_MOTION) {
        revealEl.classList.add("is-revealed");
      } else {
        revealEl.classList.remove("is-revealed");
      }
    }

    if (REDUCED_MOTION) {
      if (cursor) cursor.classList.remove("is-visible");
      setStatusLabel("Static");
      triggerReveal(scene);
      return;
    }

    if (!inViewport || document.hidden) {
      triggerReveal(scene);
      return;
    }

    if (isHovered && !forceAnimate) {
      setStatusLabel("Paused");
      triggerReveal(scene);
      return;
    }

    setStatusLabel("Auto-playing");

    // Animate SVG cursor to the scene's interactive target and trigger a click ripple
    const targetEl = viewport.querySelector(`[data-wt-target="${scene.id}"]`);
    if (cursor && targetEl) {
      scheduleTimer(() => {
        if (seqToken !== myToken) return;
        const vpRect = viewport.getBoundingClientRect();
        const tRect = targetEl.getBoundingClientRect();
        if (vpRect.width <= 0 || tRect.width <= 0) {
          triggerReveal(scene);
          return;
        }
        const tx = clamp(tRect.left - vpRect.left + tRect.width * 0.54, 18, vpRect.width - 28);
        const ty = clamp(tRect.top - vpRect.top + tRect.height * 0.55, 18, vpRect.height - 28);

        if (!cursorInitialized) {
          cursorInitialized = true;
          const startX = clamp(tx - 64, 18, vpRect.width - 28);
          const startY = clamp(ty + 42, 18, vpRect.height - 28);
          cursor.style.transition = "none";
          cursor.style.transform = `translate3d(${startX.toFixed(1)}px, ${startY.toFixed(1)}px, 0)`;
          void cursor.offsetWidth;
          cursor.style.transition = "";
        }

        cursor.classList.add("is-visible");
        requestAnimationFrame(() => {
          if (seqToken !== myToken) return;
          cursor.style.transform = `translate3d(${tx.toFixed(1)}px, ${ty.toFixed(1)}px, 0)`;
        });
      }, 60);

      // Fire click press + ripple when cursor arrives
      scheduleTimer(() => {
        if (seqToken !== myToken) return;
        cursor.classList.add("is-clicking");
        targetEl.classList.add("is-pressed");
        if (ripple) {
          ripple.classList.remove("is-popping", "is-amber");
          void ripple.offsetWidth;
          if (scene.rippleTone) ripple.classList.add(scene.rippleTone);
          ripple.classList.add("is-popping");
        }
      }, 680);

      // Release click & reveal outcome
      scheduleTimer(() => {
        if (seqToken !== myToken) return;
        cursor.classList.remove("is-clicking");
        targetEl.classList.remove("is-pressed");
        triggerReveal(scene);
      }, 840);
    } else {
      scheduleTimer(() => {
        if (seqToken !== myToken) return;
        triggerReveal(scene);
      }, 320);
    }

    // Auto-advance to next scene (unless hovered)
    const nextDelay = holdDurationOverride ?? scene.duration;
    scheduleTimer(() => {
      if (seqToken !== myToken || !inViewport || document.hidden || isHovered) {
        return;
      }
      playScene((currentIdx + 1) % scenes.length);
    }, nextDelay);
  }

  // Clickable scene pills for instant manual inspection
  pills.forEach((pill) => {
    pill.addEventListener("click", () => {
      const targetId = Number(pill.getAttribute("data-wt-scene"));
      const targetIdx = scenes.findIndex((s) => s.id === targetId);
      if (targetIdx >= 0) {
        playScene(targetIdx, 5600, true);
      }
    });
  });

  // Gentle pause on hover so judges can read any scene without interruption
  const hoverTarget = motionFrame || walkthrough;
  hoverTarget.addEventListener("pointerenter", () => {
    if (REDUCED_MOTION) return;
    isHovered = true;
    clearScheduled();
    clearPressedStates();
    triggerReveal(scenes[currentIdx]);
    setStatusLabel("Paused");
  });

  hoverTarget.addEventListener("pointerleave", () => {
    if (REDUCED_MOTION) return;
    isHovered = false;
    setStatusLabel("Auto-playing");
    if (inViewport && !document.hidden) {
      scheduleTimer(() => {
        if (!isHovered && inViewport && !document.hidden) {
          playScene((currentIdx + 1) % scenes.length);
        }
      }, 1100);
    }
  });

  // Pause loop when off-screen to save CPU
  if (typeof IntersectionObserver !== "undefined") {
    const io = new IntersectionObserver(
      (entries) => {
        const vis = entries[0]?.isIntersecting ?? true;
        inViewport = vis;
        if (!vis) {
          seqToken += 1;
          clearScheduled();
          clearPressedStates();
        } else if (!REDUCED_MOTION && !document.hidden && !isHovered) {
          playScene(currentIdx);
        }
      },
      { threshold: 0.1 },
    );
    io.observe(walkthrough);
  }

  document.addEventListener("visibilitychange", () => {
    if (document.hidden) {
      seqToken += 1;
      clearScheduled();
      clearPressedStates();
    } else if (inViewport && !REDUCED_MOTION && !isHovered) {
      playScene(currentIdx);
    }
  });

  // Initial boot: static Scene 4 under reduced motion, or smooth Scene 1 -> 4 cursor loop
  playScene(currentIdx);
}

/* ============================================================================
   BOOT
   ============================================================================ */

function boot() {
  if (document.body?.getAttribute("data-page") !== "landing") return;
  initMotionChoreography();
  initHeroThreeScene();
  initBenchmarkThreeDeck();
  initStagePreviewLoop();
}

if (document.readyState === "loading") {
  document.addEventListener("DOMContentLoaded", boot, { once: true });
} else {
  boot();
}
