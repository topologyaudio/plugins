-- Linked-read host test for Topology Align, Unmask and Meter, run by Scripts/__startup.lua of the private REAPER
-- (topology-qa/reaper-host) when IJ_TAP_TEST_SCRIPT names this file. Everything is scripted; no plugin window opens.
-- Tracks: Tone (1 kHz at -23 dBFS, Meter in its own mode: the stereo source for the linked Meter), Ref (band noise,
-- Mono at neutral: the source for Align and Unmask), AlignT (Ref 2.5 ms late, upside down, Align), UnmaskT (noise
-- sharing only the 2 kHz band with Ref, Unmask), MeterT (quiet noise, Meter set to "Linked track").
-- Phase 1 (IJ_TAP_PICK set): build, render offline, play in real time with the master muted, save, quit.
-- Phase 2 (no pick hint): reopen the saved project, play, render, quit. The readings go to IJ_TAP_LOG.
local T = os.getenv("HT_DIR"):gsub("\\", "/")
local OUT = T .. "/out-" .. (os.getenv("HT_FORMAT") or "VST3")
local PHASE = tonumber(os.getenv("HT_PHASE") or "1")
local FORMAT = os.getenv("HT_FORMAT") or "VST3"
local RPP = OUT .. "/linked.rpp"
local LENGTH = 10.0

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
      if not ok then say("ERROR " .. tostring(err)); say("DONE failed"); reaper.Main_OnCommand(40004, 0) end
    else
      reaper.defer(tick)
    end
  end
  tick()
end
local function quit()
  say("DONE ok")
  reaper.Main_OnCommand(40004, 0) -- File: Quit REAPER
end
local function render(pattern)
  reaper.OnStopButton()
  -- an existing file would make REAPER ask before overwriting; nobody can answer on the test desktop
  for _, name in ipairs({ "Tone", "Ref", "AlignT", "UnmaskT", "MeterT" }) do os.remove(OUT .. "/" .. name .. "-" .. pattern .. ".wav") end
  reaper.GetSetProjectInfo_String(0, "RENDER_FILE", OUT, true)
  reaper.GetSetProjectInfo_String(0, "RENDER_PATTERN", "$track-" .. pattern, true)
  reaper.GetSetProjectInfo_String(0, "RENDER_FORMAT", "ZXZhZiAAAQ==", true) -- WAV, 32-bit float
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
  reaper.Main_OnCommand(42230, 0) -- render using the most recent settings, auto-close
  say(("render %s done (%.1f s)"):format(pattern, reaper.time_precise() - t0))
end
local function play_then(seconds, fn)
  reaper.SetMediaTrackInfo_Value(reaper.GetMasterTrack(0), "B_MUTE", 1) -- nothing reaches the speakers
  reaper.SetEditCurPos(0, false, false)
  reaper.OnPlayButton()
  say("playing " .. seconds .. " s (master muted)")
  after(seconds, function()
    reaper.OnStopButton()
    reaper.SetMediaTrackInfo_Value(reaper.GetMasterTrack(0), "B_MUTE", 0)
    after(0.6, fn)
  end)
end
local function param_index(tr, fx, name)
  for i = 0, reaper.TrackFX_GetNumParams(tr, fx) - 1 do
    local _, n = reaper.TrackFX_GetParamName(tr, fx, i, "")
    if n == name then return i end
  end
  return -1
end
local function track_with(name, media, plugin)
  local idx = reaper.CountTracks(0)
  reaper.InsertTrackAtIndex(idx, true)
  local tr = reaper.GetTrack(0, idx)
  reaper.GetSetMediaTrackInfo_String(tr, "P_NAME", name, true)
  local item = reaper.AddMediaItemToTrack(tr)
  local take = reaper.AddTakeToMediaItem(item)
  reaper.SetMediaItemTake_Source(take, reaper.PCM_Source_CreateFromFile(T .. "/media/" .. media))
  reaper.SetMediaItemInfo_Value(item, "D_POSITION", 0)
  reaper.SetMediaItemInfo_Value(item, "D_LENGTH", LENGTH + 1)
  local fx = reaper.TrackFX_AddByName(tr, FORMAT .. ":Topology " .. plugin, false, -1)
  local _, shown = reaper.TrackFX_GetFXName(tr, fx, "")
  say(("%s: %s -> fx %d (%s)"):format(name, plugin, fx, tostring(shown)))
  if fx < 0 then error(plugin .. " did not load as " .. FORMAT) end
  reaper.TrackFX_Show(tr, fx, 2) -- make sure no floating window is open
  return tr, fx
end

local function phase1()
  say("phase 1 " .. FORMAT .. ", REAPER " .. reaper.GetAppVersion() .. ", IJ_TAP_PICK=" .. tostring(os.getenv("IJ_TAP_PICK")))
  reaper.Main_openProject("noprompt:" .. T .. "/empty.rpp")
  reaper.GetSetProjectInfo(0, "PROJECT_SRATE", 48000, true)
  reaper.GetSetProjectInfo(0, "PROJECT_SRATE_USE", 1, true)
  track_with("Tone", "tone.wav", "Meter")
  track_with("Ref", "ref.wav", "Mono")
  track_with("AlignT", "alignt.wav", "Align")
  track_with("UnmaskT", "unmaskt.wav", "Unmask")
  local mt, mfx = track_with("MeterT", "metert.wav", "Meter")
  local mode = param_index(mt, mfx, "Measure")
  reaper.TrackFX_SetParamNormalized(mt, mfx, mode, 1.0) -- "Linked track"
  local _, shown = reaper.TrackFX_GetFormattedParamValue(mt, mfx, mode, "")
  say("MeterT Measure param " .. mode .. " = " .. tostring(shown))
  reaper.UpdateArrange()
  -- the picks happen on the plugins' own threads while the sources play: play first, then render
  play_then(LENGTH, function()
    say("MARK render")
    render("p1")
    say("MARK play2")
    play_then(LENGTH, function()
      reaper.Main_SaveProjectEx(0, RPP, 0)
      reaper.Main_openProject("noprompt:" .. RPP) -- ties the tab to the file, so quitting asks nothing
      say("saved " .. RPP)
      after(1.0, quit)
    end)
  end)
end

local function phase2()
  say("phase 2 (reopen) " .. FORMAT .. ", IJ_TAP_PICK=" .. tostring(os.getenv("IJ_TAP_PICK")))
  reaper.Main_openProject("noprompt:" .. RPP)
  after(2.0, function()
    say("MARK play")
    play_then(LENGTH, function()
      say("MARK render")
      render("p2")
      after(1.0, quit)
    end)
  end)
end

local ok, err = xpcall(PHASE == 2 and phase2 or phase1, debug.traceback)
if not ok then say("ERROR " .. tostring(err)); say("DONE failed"); reaper.Main_OnCommand(40004, 0) end
