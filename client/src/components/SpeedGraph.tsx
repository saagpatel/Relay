import { onMount, onCleanup, createEffect, createSignal } from "solid-js";
import type { SpeedDataPoint } from "../stores/transfer";

interface Props {
  speedHistory: SpeedDataPoint[];
}

/** The graph's colors, read from the theme variables in app.css. */
interface Palette {
  background: string;
  text: string;
  textStrong: string;
  grid: string;
  axis: string;
  line: string;
}

function readPalette(): Palette {
  const styles = getComputedStyle(document.documentElement);
  const read = (name: string) => styles.getPropertyValue(name).trim();
  return {
    background: read("--bg-primary"),
    text: read("--text-secondary"),
    textStrong: read("--text-primary"),
    grid: read("--border-subtle"),
    axis: read("--border-primary"),
    line: read("--accent-line"),
  };
}

export default function SpeedGraph(props: Props) {
  let canvasRef: HTMLCanvasElement | undefined;
  // Bumped whenever the theme changes so the graph redraws in the new colors.
  const [themeVersion, setThemeVersion] = createSignal(0);

  onMount(() => {
    const observer = new MutationObserver(() => setThemeVersion((v) => v + 1));
    observer.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["class"],
    });
    onCleanup(() => observer.disconnect());

    // Redraw when speed history or the theme changes
    createEffect(() => {
      themeVersion();
      if (canvasRef) {
        drawGraph(canvasRef, props.speedHistory, readPalette());
      }
    });
  });

  function drawGraph(
    canvas: HTMLCanvasElement,
    history: SpeedDataPoint[],
    palette: Palette
  ) {
    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    const width = canvas.width;
    const height = canvas.height;
    const padding = 30;

    // Clear canvas
    ctx.fillStyle = palette.background;
    ctx.fillRect(0, 0, width, height);

    if (history.length < 2) {
      // Not enough data points
      ctx.fillStyle = palette.text;
      ctx.font = "12px Inter, sans-serif";
      ctx.textAlign = "center";
      ctx.fillText("Waiting for data...", width / 2, height / 2);
      return;
    }

    // Find max speed for scaling
    const maxSpeed = Math.max(...history.map(p => p.speedBps), 1); // At least 1 to avoid division by zero
    const minTimestamp = history[0].timestamp;
    const maxTimestamp = history[history.length - 1].timestamp;
    const timeRange = maxTimestamp - minTimestamp || 1;

    // The labels of the speed axis, and room for the widest of them.
    const labels = [0, 1, 2, 3, 4].map((i) => formatSpeed(maxSpeed * (1 - i / 4)));
    ctx.font = "10px Inter, sans-serif";
    const left = Math.ceil(Math.max(...labels.map((l) => ctx.measureText(l).width))) + 10;

    // Draw grid lines
    ctx.strokeStyle = palette.grid;
    ctx.lineWidth = 1;
    for (let i = 0; i <= 4; i++) {
      const y = padding + (height - 2 * padding) * (i / 4);
      ctx.beginPath();
      ctx.moveTo(left, y);
      ctx.lineTo(width - padding, y);
      ctx.stroke();
    }

    // Draw axes
    ctx.strokeStyle = palette.axis;
    ctx.lineWidth = 2;
    ctx.beginPath();
    ctx.moveTo(left, padding);
    ctx.lineTo(left, height - padding);
    ctx.lineTo(width - padding, height - padding);
    ctx.stroke();

    // Draw line graph
    ctx.strokeStyle = palette.line;
    ctx.lineWidth = 2;
    ctx.beginPath();

    history.forEach((point, i) => {
      const x = left + ((point.timestamp - minTimestamp) / timeRange) * (width - left - padding);
      const y = height - padding - (point.speedBps / maxSpeed) * (height - 2 * padding);

      if (i === 0) {
        ctx.moveTo(x, y);
      } else {
        ctx.lineTo(x, y);
      }
    });

    ctx.stroke();

    // Fill area under the curve
    ctx.fillStyle = palette.line;
    ctx.globalAlpha = 0.2;
    ctx.lineTo(width - padding, height - padding);
    ctx.lineTo(left, height - padding);
    ctx.closePath();
    ctx.fill();
    ctx.globalAlpha = 1;

    // Draw labels
    ctx.fillStyle = palette.text;
    ctx.textAlign = "right";

    // Y-axis labels (speed)
    labels.forEach((label, i) => {
      ctx.fillText(label, left - 5, padding + (height - 2 * padding) * (i / 4) + 3);
    });

    // Current speed label
    const currentSpeed = history[history.length - 1]?.speedBps || 0;
    ctx.fillStyle = palette.textStrong;
    ctx.font = "12px Inter, sans-serif";
    ctx.textAlign = "left";
    ctx.fillText(`Current: ${formatSpeed(currentSpeed)}`, left + 5, padding + 15);
  }

  function formatSpeed(bps: number): string {
    const mbps = bps / 1_000_000;
    if (mbps >= 1) {
      return `${mbps.toFixed(1)} MB/s`;
    }
    const kbps = bps / 1_000;
    return `${kbps.toFixed(0)} KB/s`;
  }

  return (
    <div class="mt-4 p-4 bg-bar rounded-lg border border-line-subtle">
      <h3 class="text-xs text-muted mb-2">Transfer Speed</h3>
      <canvas
        ref={canvasRef}
        width={400}
        height={150}
        class="w-full"
        style={{ "image-rendering": "crisp-edges" }}
      />
    </div>
  );
}
