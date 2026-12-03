-- Topology dial-link host test, run inside the private REAPER testbed by Scripts/__startup.lua.
-- Phase 1: Key track (pulsed tone, FET-76) and Bed track (steady noise, G-Bus whose Make Up dial is linked to the
--   FET-76 instance through IJ_MODS_PICK). Render the Bed dry (G-Bus bypassed) and linked, play in real time with the
--   master muted, save, quit.
-- Phase 2: reopen the saved project with no pick hint (the link has to come back from the saved state), render, quit.
local T = os.getenv("IJ_TAP_TESTBED"):gsub("\\", "/")
local OUT = T .. "/out"
local PHASE = tonumber(os.getenv("IJ_TAP_PHASE") or "1")
local RPP = OUT .. "/modstest.rpp"
local LENGTH = 8.5
local FORMAT = os.getenv("IJ_TEST_FORMAT") or "CLAP" -- or VST3

local function say(s)
  local f = io.open(OUT .. "/test.log", "a")
  f:write(os.date("%H:%M:%S ") .. tostring(s) .. "\n")
  f:close()
end
local function after(seconds, fn)
  local t0 = reaper.time_precise()
  local function tick()
    if reaper.time_precise() - t0 >= seconds then
      local ok, err = xpcall(fn, debug.traceback)
      if not ok then say("ERROR " .. tostring(err)); say("DONE failed") end
    else
      reaper.defer(tick)
    end
  end
  tick()
end
local function render(pattern)
  reaper.OnStopButton()
  for _, name in ipairs({ "Key", "Bed" }) do os.remove(OUT .. "/" .. name .. "-" .. pattern .. ".wav") end
  reaper.GetSetProjectInfo_String(0, "RENDER_FILE", OUT, true)
  reaper.GetSetProjectInfo_String(0, "RENDER_PATTERN", "$track-" .. pattern, true)
  reaper.GetSetProjectInfo_String(0, "RENDER_FORMAT", "ZXZhdxgAAQ==", true) -- WAV, 24-bit
  reaper.GetSetProjectInfo(0, "RENDER_SETTINGS", 3, true) -- stems of the selected tracks
  reaper.GetSetProjectInfo(0, "RENDER_CHANNELS", 2, true)
  reaper.GetSetProjectInfo(0, "RENDER_SRATE", 48000, true)
  reaper.GetSetProjectInfo(0, "RENDER_ADDTOPROJ", 0, true)
  reaper.GetSetProjectInfo(0, "RENDER_NORMALIZE", 0, true)
  reaper.GetSetProjectInfo(0, "RENDER_BOUNDSFLAG", 0, true)
  reaper.GetSetProjectInfo(0, "RENDER_STARTPOS", 0, true)
  reaper.GetSetProjectInfo(0, "RENDER_ENDPOS", LENGTH, true)
  reaper.GetSetProjectInfo(0, "RENDER_TAILFLAG", 0, true)
  for i = 0, reaper.CountTracks(0) - 1 do reaper.SetTrackSelected(reaper.GetTrack(0, i), true) end
  local t0 = reaper.time_precise()
  reaper.Main_OnCommand(42230, 0)
  say(("render %s done (%.1f s)"):format(pattern, reaper.time_precise() - t0))
end
local function play_then(seconds, fn)
  reaper.SetMediaTrackInfo_Value(reaper.GetMasterTrack(0), "B_MUTE", 1) -- nothing reaches the speakers
  reaper.SetEditCurPos(0, false, false)
  reaper.OnPlayButton()
  after(seconds, function()
    reaper.OnStopButton()
    reaper.SetMediaTrackInfo_Value(reaper.GetMasterTrack(0), "B_MUTE", 0)
    after(0.6, fn)
  end)
end
local function quit()
  say("DONE ok")
  reaper.Main_OnCommand(40004, 0) -- File: Quit REAPER
end
local function show_params(tr, fx)
  local names = {}
  for i = 0, reaper.TrackFX_GetNumParams(tr, fx) - 1 do
    local _, n = reaper.TrackFX_GetParamName(tr, fx, i, "")
    local _, v = reaper.TrackFX_GetFormattedParamValue(tr, fx, i, "")
    names[#names + 1] = n .. "=" .. v
  end
  say("  params: " .. table.concat(names, ", "))
end
local function track_with(name, media, plugin)
  local idx = reaper.CountTracks(0)
  reaper.InsertTrackAtIndex(idx, true)
  local tr = reaper.GetTrack(0, idx)
  reaper.GetSetMediaTrackInfo_String(tr, "P_NAME", name, true)
  reaper.SetOnlyTrackSelected(tr)
  reaper.SetEditCurPos(0, false, false)
  reaper.InsertMedia(T .. "/media/" .. media, 0)
  local fx = reaper.TrackFX_AddByName(tr, plugin, false, -1)
  local _, shown = reaper.TrackFX_GetFXName(tr, fx, "")
  say(("%s: %s -> fx %d (%s)"):format(name, plugin, fx, tostring(shown)))
  return tr, fx
end

local function phase1()
  say("phase 1, REAPER " .. reaper.GetAppVersion() .. ", IJ_MODS_PICK=" .. tostring(os.getenv("IJ_MODS_PICK")))
  reaper.GetSetProjectInfo(0, "PROJECT_SRATE", 48000, true)
  reaper.GetSetProjectInfo(0, "PROJECT_SRATE_USE", 1, true)
  local key, fet = track_with("Key", "key.wav", FORMAT .. ":Topology FET-76")
  local bed, gbus = track_with("Bed", "bed.wav", FORMAT .. ":Topology G-Bus")
  if fet < 0 or gbus < 0 then say("ERROR a plugin did not load"); return quit() end
  show_params(bed, gbus)
  reaper.UpdateArrange()
  -- the pick thread looks for the source a few times a second; give it time before the first render
  after(6, function()
    reaper.TrackFX_SetEnabled(bed, gbus, false)
    render("dry")
    reaper.TrackFX_SetEnabled(bed, gbus, true)
    render("link")
    show_params(bed, gbus)
    play_then(9, function()
      reaper.Main_SaveProjectEx(0, RPP, 0)
      reaper.Main_openProject("noprompt:" .. RPP) -- ties the tab to the file, so quitting asks nothing
      say("saved " .. RPP)
      after(1.5, quit)
    end)
  end)
end

local function phase2()
  say("phase 2 (reopen), IJ_MODS_PICK=" .. tostring(os.getenv("IJ_MODS_PICK")))
  reaper.Main_openProject("noprompt:" .. RPP)
  after(6, function()
    local bed = reaper.GetTrack(0, 1)
    -- the link has to come back from the saved project: nothing else tells G-Bus about it
    reaper.TrackFX_SetEnabled(bed, 0, false)
    render("dry")
    reaper.TrackFX_SetEnabled(bed, 0, true)
    after(1.0, function()
      render("link")
      show_params(bed, 0)
      after(1.0, quit)
    end)
  end)
end

local ok, err = xpcall(PHASE == 2 and phase2 or phase1, debug.traceback)
if not ok then say("ERROR " .. tostring(err)); say("DONE failed") end
