-- Local allocation for the 8606 talent window. The server only accepts
-- individual ranks, so commit them in tier order and wait for each reply.
local panel, learn = PlayerTalentFrame, PlayerTalentFrameCancelButton
if not panel or not learn or panel.allocationInstalled then return end
local info, tabInfo, points = GetTalentInfo, GetTalentTabInfo, UnitCharacterPoints
local update, updatePoints = TalentFrame_Update, TalentFrame_UpdateTalentPoints
local drawing, batch, waiting, targetFree, targets
local zh = GetLocale() == "zhCN" or GetLocale() == "zhTW"
local caption = zh and "学习" or "Learn"
local function refresh()
    if panel:IsShown() then TalentFrame_Update(panel) end
end
-- Redirect only the synchronous stock redraw. The rest of the UI, including
-- other talent consumers, continues to read confirmed ranks.
local function previewInfo(tab, index, inspect, ...)
    if not drawing or inspect then return info(tab, index, inspect, ...) end
    local n, icon, tier, col, rank, max, special, met, preview, allowed = info(tab, index)
    if targets and targets[tab] then preview = targets[tab][index] or preview end
    return n, icon, tier, col, preview or rank, max, special, allowed, preview, allowed
end
local function previewTab(tab, inspect, ...)
    if not drawing or inspect then return tabInfo(tab, inspect, ...) end
    local name, icon, spent, texture = tabInfo(tab)
    for index=1,GetNumTalents(tab) do
        local _,_,_,_,rank,_,_,_,preview = info(tab,index)
        if targets and targets[tab] then preview = targets[tab][index] or preview end
        spent = spent + (preview or rank) - rank
    end
    return name, icon, spent, texture
end
local prereqs = GetTalentPrereqs
function TalentFrame_Update(frame)
    if frame ~= panel or drawing then return update(frame) end
    drawing = true
    GetTalentInfo, GetTalentTabInfo = previewInfo, previewTab
    GetTalentPrereqs = function(tab,index,inspect)
        return prereqs(tab,index,inspect,false,nil,true)
    end
    local ok, err = pcall(update, frame)
    GetTalentInfo, GetTalentTabInfo, GetTalentPrereqs = info, tabInfo, prereqs
    drawing = false
    if not ok then error(err) end
    learn:SetText(batch and "..." or caption)
    if batch or GetGroupPreviewTalentPointsSpent()==0 then learn:Disable() else learn:Enable() end
end
function TalentFrame_UpdateTalentPoints(frame)
    updatePoints(frame)
    if frame==panel then
        panel.talentPoints = targetFree or (points("player") - GetGroupPreviewTalentPointsSpent())
        PlayerTalentFrameTalentPointsText:SetText(panel.talentPoints)
    end
end
local function tooltip(button)
    GameTooltip:SetOwner(button,"ANCHOR_RIGHT")
    GameTooltip:SetTalent(panel.currentSelectedTab,button:GetID(),false,false,nil,true)
    GameTooltip:AddLine(zh and "左键预加，右键撤回。点击学习后生效。" or "Left-click to add, right-click to undo. Click Learn to apply.",1,0.82,0,1)
    GameTooltip:Show()
end
local original = PlayerTalentFrameTalent_OnClick
local function allocate(button, key)
    if IsModifiedClick("CHATLINK") then return original() end
    if batch or not panel:IsShown() then return end
    local tab, index = panel.currentSelectedTab, button:GetID()
    AddPreviewTalentPoints(tab,index,key=="RightButton" and -1 or 1)
    refresh()
    if GameTooltip:IsOwned(button) then tooltip(button) end
end
for i=1,MAX_NUM_TALENTS do
    local b = getglobal("PlayerTalentFrameTalent"..i)
    if b then
        b:RegisterForClicks("LeftButtonUp","RightButtonUp")
        b:SetScript("OnClick",allocate)
        b:SetScript("OnEnter",tooltip)
    end
end
learn:SetText(caption)
learn:Disable()
local hide = panel:GetScript("OnHide")
panel:SetScript("OnHide",function(...)
    ResetGroupPreviewTalentPoints()
    learn:Disable()
    if hide then hide(...) end
end)
local driver=CreateFrame("Frame")
local function finish(failed)
    driver:SetScript("OnUpdate",nil)
    batch,waiting,targetFree,targets=nil,nil,nil,nil
    ResetGroupPreviewTalentPoints()
    refresh()
    if failed then
        UIErrorsFrame:AddMessage(zh and "学习中断，请核对已学天赋和剩余点数。" or "Learning interrupted. Check your talents and remaining points.",1,0.2,0.2)
    end
end
local function advance()
    local nextRank=batch[1]
    if not nextRank then return finish(false) end
    local _,_,_,_,rank=info(nextRank.tab,nextRank.index)
    local free=points("player")
    if waiting then
        if rank==nextRank.rank and free==waiting.free-1 then
            table.remove(batch,1)
            waiting=nil
            if not batch[1] then finish(false) end
        elseif GetTime()-waiting.time>5 then finish(true) end
    elseif rank~=nextRank.rank-1 or free<1 then
        finish(true)
    else
        waiting={time=GetTime(),free=free}
        LearnTalent(nextRank.tab,nextRank.index)
    end
end
learn:SetScript("OnClick",function()
    if batch or not panel:IsShown() or GetGroupPreviewTalentPointsSpent()==0 then return end
    -- Keep the planned numbers on screen until the last acknowledgment,
    -- including the intermediate removal of an old rank during replacement.
    batch={}
    targets={}
    targetFree=points("player")-GetGroupPreviewTalentPointsSpent()
    for tab=1,GetNumTalentTabs() do
        targets[tab]={}
        for index=1,GetNumTalents(tab) do
            local _,_,tier,_,rank,_,_,_,preview=info(tab,index)
            if preview>rank then targets[tab][index]=preview end
            for r=rank+1,preview do
                table.insert(batch,{tab=tab,tier=tier,index=index,rank=r})
            end
        end
    end
    table.sort(batch,function(a,b)
        if a.tab~=b.tab then return a.tab<b.tab end
        if a.tier~=b.tier then return a.tier<b.tier end
        if a.index~=b.index then return a.index<b.index end
        return a.rank<b.rank
    end)
    ResetGroupPreviewTalentPoints()
    refresh()
    driver:SetScript("OnUpdate",advance)
end)
driver:RegisterEvent("PLAYER_LEAVING_WORLD")
driver:SetScript("OnEvent",function()
    driver:SetScript("OnUpdate",nil)
    batch,waiting,targetFree,targets=nil,nil,nil,nil
    ResetGroupPreviewTalentPoints()
end)
panel.allocationInstalled=true
refresh()
