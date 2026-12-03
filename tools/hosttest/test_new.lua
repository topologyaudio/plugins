-- Topology new plugins: load each as VST3 on one track at neutral settings and check the render
-- nulls against the same track with the chain bypassed (REAPER compensates their latency).
local T = os.getenv("IJ_TAP_TESTBED"):gsub("\\", "/")
local OUT = T .. "/out"
local LENGTH = 8.0
local function say(s)
  local f = io.open(OUT .. "/test.log", "a")
  f:write(os.date("%H:%M:%S ") .. tostring(s) .. "\n")
  f:close()
end
local function render(pattern)
  os.remove(OUT .. "/Chain-" .. pattern .. ".wav")
  reaper.GetSetProjectInfo_String(0, "RENDER_FILE", OUT, true)
  reaper.GetSetProjectInfo_String(0, "RENDER_PATTERN", "$track-" .. pattern, true)
  reaper.GetSetProjectInfo_String(0, "RENDER_FORMAT", "ZXZhZiAAAQ==", true) -- WAV, 32-bit float
  reaper.GetSetProjectInfo(0, "RENDER_SETTINGS", 3, true)
  reaper.GetSetProjectInfo(0, "RENDER_CHANNELS", 2, true)
  reaper.GetSetProjectInfo(0, "RENDER_SRATE", 48000, true)
  reaper.GetSetProjectInfo(0, "RENDER_ADDTOPROJ", 0, true)
  reaper.GetSetProjectInfo(0, "RENDER_NORMALIZE", 0, true)
  reaper.GetSetProjectInfo(0, "RENDER_BOUNDSFLAG", 0, true)
  reaper.GetSetProjectInfo(0, "RENDER_STARTPOS", 0, true)
  reaper.GetSetProjectInfo(0, "RENDER_ENDPOS", LENGTH, true)
  reaper.GetSetProjectInfo(0, "RENDER_TAILFLAG", 0, true)
  reaper.SetTrackSelected(reaper.GetTrack(0, 0), true)
  reaper.Main_OnCommand(42230, 0)
  say("render " .. pattern .. " done")
end
local function main()
  say("new plugins, REAPER " .. reaper.GetAppVersion())
  reaper.GetSetProjectInfo(0, "PROJECT_SRATE", 48000, true)
  reaper.GetSetProjectInfo(0, "PROJECT_SRATE_USE", 1, true)
  reaper.InsertTrackAtIndex(0, true)
  local tr = reaper.GetTrack(0, 0)
  reaper.GetSetMediaTrackInfo_String(tr, "P_NAME", "Chain", true)
  reaper.SetOnlyTrackSelected(tr)
  reaper.SetEditCurPos(0, false, false)
  local item = reaper.AddMediaItemToTrack(tr)
  local take = reaper.AddTakeToMediaItem(item)
  local src = reaper.PCM_Source_CreateFromFile(T .. "/media/bed.wav")
  reaper.SetMediaItemTake_Source(take, src)
  reaper.SetMediaItemInfo_Value(item, "D_POSITION", 0)
  reaper.SetMediaItemInfo_Value(item, "D_LENGTH", LENGTH)
  say("items on the track: " .. reaper.CountTrackMediaItems(tr))
  local names = { "Meter", "Unmask", "Mono", "Align", "Limiter" }
  for _, n in ipairs(names) do
    local fx = reaper.TrackFX_AddByName(tr, "VST3:Topology " .. n, false, -1)
    local _, shown = reaper.TrackFX_GetFXName(tr, fx, "")
    local ok, lat = reaper.TrackFX_GetNamedConfigParm(tr, fx, "pdc")
    say(("%s -> fx %d (%s), latency %s"):format(n, fx, tostring(shown), ok and lat or "?"))
    if fx < 0 then say("ERROR " .. n .. " did not load") end
  end
  -- the limiter's ceiling at 0 dBTP: the bed peaks far below it, so nothing is limited
  local lim = reaper.TrackFX_GetCount(tr) - 1
  for i = 0, reaper.TrackFX_GetNumParams(tr, lim) - 1 do
    local _, n = reaper.TrackFX_GetParamName(tr, lim, i, "")
    if n == "Ceiling" then reaper.TrackFX_SetParamNormalized(tr, lim, i, 1.0) end
  end
  local function chain(on) for i = 0, reaper.TrackFX_GetCount(tr) - 1 do reaper.TrackFX_SetEnabled(tr, i, on) end end
  local t0 = reaper.time_precise()
  local function wait(fn)
    if reaper.time_precise() - t0 < 3 then reaper.defer(function() wait(fn) end) else fn() end
  end
  wait(function()
    chain(false); render("dry")
    chain(true); render("chain")
    say("DONE ok")
    reaper.Main_OnCommand(40004, 0)
  end)
end
local ok, err = xpcall(main, debug.traceback)
if not ok then say("ERROR " .. tostring(err)); say("DONE failed") end
