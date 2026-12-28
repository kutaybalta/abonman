export type LatLon = [number, number];
export type DayName = "mon" | "tue" | "wed" | "thu" | "fri" | "sat" | "sun";
export type TransitMode = "bus" | "metrobus" | "metro" | "tram" | "funicular" | "marmaray" | "ferry";

export interface StopRef {
  stopId: number;
  name: string;
  coords: LatLon;
}

export type RouteLeg =
  | { type: "direct_walk"; durationSec: number }
  | { type: "access_walk"; durationSec: number; to: StopRef }
  | { type: "egress_walk"; durationSec: number; from: StopRef }
  | { type: "transfer_walk"; durationSec: number; from: StopRef; to: StopRef }
  | {
      type: "transit";
      mode: TransitMode;
      line: string;
      headsign: string;
      patternId: number;
      from: StopRef;
      to: StopRef;
      departureSec: number;
      arrivalSec: number;
      departureTime: string;
      arrivalTime: string;
      durationMin: number;
      shapeRef: { offset: number; length: number };
    };

export interface RouteResult {
  tags: string[];
  departureSec: number;
  arrivalSec: number;
  durationSec: number;
  durationMin: number;
  departureTime: string;
  arrivalTime: string;
  legs: RouteLeg[];
}

export interface RouterOptions {
  dataUrl: string;
  wasmUrl?: string;
}

export interface RouteQuery {
  from: LatLon;
  to: LatLon;
  time?: string | number;
  day?: DayName | number;
}

export interface RouterClient {
  stats: { stops: number; patterns: number };
  route(query: RouteQuery): Promise<RouteResult[]>;
  getRouteGeoJSON(route: RouteResult, endpoints?: { from?: LatLon; to?: LatLon }): Promise<any>;
  destroy(): void;
}

export function createRouter(options: RouterOptions): Promise<RouterClient>;
