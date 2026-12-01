// Browser acceptance for ?probe=1. All sampled attachments belong to the live sandbox frame.
const requireThat = (condition, message) => { if (!condition) throw new Error(message); };
const linear = (byte) => {
  const x = byte / 255;
  return x <= 0.04045 ? x / 12.92 : ((x + 0.055) / 1.055) ** 2.4;
};

export async function sampleFrame(demo, covered, opacity, glass = false) {
  const [device, color, depth, panelX, panelY, hudX, hudY] = demo.probe_frame(covered, opacity, glass);
  device.pushErrorScope('validation');
  const stride = Math.ceil(depth.width * 4 / 256) * 256;
  // WebGPU requires an entire subresource when copying a depth aspect to a buffer.
  const depthOffset = 8;
  const buffer = device.createBuffer({size: depthOffset + stride * depth.height,
    usage: GPUBufferUsage.COPY_DST | GPUBufferUsage.MAP_READ});
  try {
    const encoder = device.createCommandEncoder();
    for (const [x, y, offset] of [[panelX, panelY, 0], [hudX, hudY, 4]]) {
      encoder.copyTextureToBuffer({texture: color, origin: [x, y]}, {buffer, offset}, [1, 1]);
    }
    encoder.copyTextureToBuffer({texture: depth, aspect: 'depth-only'},
      {buffer, offset: depthOffset, bytesPerRow: stride}, [depth.width, depth.height]);
    device.queue.submit([encoder.finish()]);
    // Submit the copies in the same browser task in which getCurrentTexture acquired the frame.
    const validation = await device.popErrorScope();
    requireThat(!validation, validation?.message);
    await buffer.mapAsync(GPUMapMode.READ);
    const bytes = buffer.getMappedRange();
    const pixel = (offset) => {
      const rgba = Array.from(new Uint8Array(bytes, offset, 4));
      if (color.format.startsWith('bgra')) [rgba[0], rgba[2]] = [rgba[2], rgba[0]];
      return rgba;
    };
    const z = new DataView(bytes).getFloat32(depthOffset + panelY * stride + panelX * 4, true);
    return {point: [panelX, panelY], panel: pixel(0), preview: pixel(4), depth: z};
  } finally {
    buffer.destroy();
  }
}

export async function verifyFrame(demo, canvas) {
  const dpr = devicePixelRatio;
  requireThat([1, 2].includes(dpr), `Expected DPR 1 or 2, got ${dpr}`);
  requireThat(canvas.width === Math.round(canvas.clientWidth * dpr) &&
              canvas.height === Math.round(canvas.clientHeight * dpr), 'Unexpected canvas backing extent');
  const visible = await sampleFrame(demo, false, 1);
  const covered = await sampleFrame(demo, true, 1);
  const under = await sampleFrame(demo, false, 0);
  const half = await sampleFrame(demo, false, 0.5);
  const glass = await sampleFrame(demo, false, 1, true);
  const fail = (what) => `${what} at DPR ${dpr}\n${JSON.stringify({visible, covered, under, half, glass})}`;

  // The translucent world UI tests depth without writing it. With the cube moved away the
  // depth under the button is clear zero. The covering cube is ~2 world units from near=0.1.
  requireThat(visible.depth === 0 && covered.depth > 0.025 && covered.depth < 0.12,
    fail('Expected Reverse-Z clear and foreground cube depth'));
  requireThat(visible.panel[3] === 255 && visible.panel.slice(0, 3).every((byte, i) =>
    Math.abs(linear(byte) - [0.12, 0.80, 0.67][i]) < 0.025), fail('World button fill missing'));
  requireThat(covered.panel[2] > covered.panel[0] + 65 && covered.panel[3] === 255 &&
    covered.panel.slice(0, 3).some((v, i) => Math.abs(v - visible.panel[i]) > 25),
    fail('Foreground cube did not occlude the world button'));

  // The embedded opaque cube overlaps its nine-slice frame. Fading the completed group once
  // places the output halfway between the actual underlying scene and the opaque preview.
  requireThat(visible.preview[2] > visible.preview[0] + 65 &&
    visible.preview[2] > under.preview[2] + 60, fail('Isolated scene preview missing'));
  for (let i = 0; i < 3; ++i) {
    const expected = (linear(under.preview[i]) + linear(visible.preview[i])) / 2;
    requireThat(Math.abs(linear(half.preview[i]) - expected) < 0.014,
      fail(`Isolated group opacity differs on channel ${i}`));
  }
  requireThat(glass.depth === 0 && glass.panel[3] === 255 && glass.panel[1] < visible.panel[1] - 12,
    fail('HUD glass did not blur the world button'));
  requireThat(glass.preview.every((value, i) => value === visible.preview[i]), fail('Glass extended beyond its bounds'));
  return {dpr, size: [canvas.width, canvas.height], visible, covered, under, half, glass};
}
