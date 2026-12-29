import { useId } from "react";

type Direction = "in" | "out";

interface Shape {
  view: string;
  height: number;
  wide: number;
  /** Where the narrow end starts and stops, from the left. */
  narrow: [number, number];
  /** Heights of the two control points of a side, going in. */
  bend: [number, number];
}

const DESKTOP: Shape = { view: "0 0 760 132", height: 132, wide: 760, narrow: [130, 630], bend: [82, 50] };
const MOBILE: Shape = { view: "0 0 362 140", height: 140, wide: 362, narrow: [33, 329], bend: [87, 53] };

const STOPS: Record<Direction, [string, string][]> = {
  in: [
    ["a", "0.00"],
    ["a", "0.10"],
    ["m1", "0.36"],
    ["m2", "0.68"],
    ["b", "0.97"],
  ],
  out: [
    ["b", "0.03"],
    ["m2", "0.32"],
    ["m1", "0.64"],
    ["a", "0.90"],
    ["a", "1.00"],
  ],
};

/** Lines that follow the sides, so that they crowd together in the narrow end. */
const STREAMS = [0.07, 0.19, 0.31, 0.43, 0.57, 0.69, 0.81, 0.93];

function outline({ height, wide, narrow: [left, right], bend: [first, second] }: Shape, direction: Direction) {
  return direction === "in"
    ? `M0 0H${wide}C${wide} ${first} ${right} ${second} ${right} ${height}H${left}C${left} ${second} 0 ${first} 0 0Z`
    : `M${left} 0H${right}C${right} ${first} ${wide} ${second} ${wide} ${height}H0C0 ${second} ${left} ${first} ${left} 0Z`;
}

function stream({ height, wide, narrow: [left, right], bend: [first, second] }: Shape, direction: Direction, at: number) {
  const outer = Math.round(wide * at);
  const inner = Math.round(left + (right - left) * at);
  const [from, to] = direction === "in" ? [outer, inner] : [inner, outer];
  return `M${from} 0C${from} ${first} ${to} ${second} ${to} ${height}`;
}

/** The part of the shape between a wide sheet and the narrow core. */
export function TaperSvg({ direction }: { direction: Direction }) {
  const id = useId();
  return (
    <>
      {([["desktop", DESKTOP], ["mobile", MOBILE]] as const).map(([name, shape]) => (
        <svg
          key={name}
          className={`taper-svg taper-${name}`}
          viewBox={shape.view}
          preserveAspectRatio="none"
          aria-hidden="true"
        >
          <defs>
            <linearGradient id={`${id}-${name}`} x1="0" y1="0" x2="0" y2="1">
              {STOPS[direction].map(([stop, offset], index) => (
                <stop key={index} className={stop} offset={offset} />
              ))}
            </linearGradient>
            <linearGradient
              id={`${id}-${name}-stream`}
              gradientUnits="userSpaceOnUse"
              x1="0"
              y1="0"
              x2="0"
              y2={shape.height}
            >
              <stop className="stream-end" offset="0.12" />
              <stop className="stream-mid" offset="0.5" />
              <stop className="stream-end" offset="0.96" />
            </linearGradient>
          </defs>
          <path d={outline(shape, direction)} fill={`url(#${id}-${name})`} />
          <g className="streams" stroke={`url(#${id}-${name}-stream)`}>
            {STREAMS.map((at) => (
              <path key={at} d={stream(shape, direction, at)} pathLength={100} />
            ))}
          </g>
        </svg>
      ))}
    </>
  );
}

/** The rest of the shape before a run: where the prompt will go. Only a picture. */
export function RestingFlow({ model }: { model?: string }) {
  return (
    <div className="rest" aria-hidden="true">
      <div className="rest-taper">
        <TaperSvg direction="in" />
      </div>
      <div className="rest-core">
        <i className="orb orb-big" />
        {model && <span>{model}</span>}
      </div>
      <div className="rest-taper">
        <TaperSvg direction="out" />
      </div>
    </div>
  );
}
