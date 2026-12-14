import { createCatalog } from "./definition";
import { clay } from "./styles/clay";
import { critters } from "./styles/critters";
import { gaze } from "./styles/gaze";
import { gaze3d } from "./styles/gaze-3d";
import { initialFace } from "./styles/initial-face";
import { moods } from "./styles/moods";
import { pixelbot } from "./styles/pixelbot";
import { sprouts } from "./styles/sprouts";
import { thumbs } from "./styles/thumbs";
import { voxelArt } from "./styles/voxel-art";
import { voxelBot } from "./styles/voxel-bot";

export const catalog = createCatalog(
  pixelbot, moods, gaze, gaze3d, initialFace, sprouts, voxelArt, voxelBot, clay, critters, thumbs,
);
