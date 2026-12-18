// PeerParty Photon Realtime v5 real-client test: Photon's own Realtime v5 .NET client
// library (PhotonClient.dll + Photon.Realtime.dll; see ../run.ps1) against PeerParty's
// Photon servers. Run it under `peerparty.exe PhotonV5Test.exe`: the client looks up
// ns.photonengine.io as it would in a real app, and the hook answers.
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Threading;
using Photon.Client;
using Photon.Realtime;

class Cb : IConnectionCallbacks, IMatchmakingCallbacks, IInRoomCallbacks, IOnEventCallback, ILobbyCallbacks
{
    public string Name; public bool Master, Joined, InLobby, Left; public DisconnectCause? Disc;
    public List<RoomInfo> Rooms = new(); public List<EventData> Events = new(); public List<string> Notes = new();
    public PhotonHashtable RoomChanged; public Player Entered, LeftPlayer, NewMaster; public PhotonHashtable PlayerChanged;
    public string Failed;
    void N(string s) { Console.WriteLine($"{Name}: {s}"); Notes.Add(s); }
    public void OnConnected() => N("connected");
    public void OnConnectedToMaster() { Master = true; N("connected to master"); }
    public void OnDisconnected(DisconnectCause c) { Disc = c; N("disconnected " + c); }
    public void OnRegionListReceived(RegionHandler r) => N("regions " + r.EnabledRegions.Count);
    public void OnCustomAuthenticationResponse(Dictionary<string, object> d) { }
    public void OnCustomAuthenticationFailed(string m) => N("custom auth failed " + m);
    public void OnFriendListUpdate(List<FriendInfo> f) { }
    public void OnCreatedRoom() => N("created room");
    public void OnCreateRoomFailed(short c, string m) { Failed = $"create {c} {m}"; N(Failed); }
    public void OnJoinedRoom() { Joined = true; N("joined room"); }
    public void OnJoinRoomFailed(short c, string m) { Failed = $"join {c} {m}"; N(Failed); }
    public void OnJoinRandomFailed(short c, string m) { Failed = $"random {c} {m}"; N(Failed); }
    public void OnLeftRoom() { Left = true; N("left room"); }
    public void OnPlayerEnteredRoom(Player p) { Entered = p; N("player entered " + p.ActorNumber); }
    public void OnPlayerLeftRoom(Player p) { LeftPlayer = p; N("player left " + p.ActorNumber); }
    public void OnRoomPropertiesUpdate(PhotonHashtable h) { RoomChanged = h; N("room props " + h.ToStringFull()); }
    public void OnPlayerPropertiesUpdate(Player p, PhotonHashtable h) { PlayerChanged = h; N($"player {p.ActorNumber} props {h.ToStringFull()}"); }
    public void OnMasterClientSwitched(Player p) { NewMaster = p; N("master is now " + p.ActorNumber); }
    public void OnEvent(EventData e) { if (e.Code < 200) { Events.Add(e); N($"event {e.Code} from {e.Sender}"); } }
    public void OnJoinedLobby() { InLobby = true; N("joined lobby"); }
    public void OnLeftLobby() { }
    public void OnRoomListUpdate(List<RoomInfo> l) { Rooms = l; N("room list " + l.Count); }
    public void OnLobbyStatisticsUpdate(List<TypedLobbyInfo> s) { }
}

static class Program
{
    const string App = "7b1e5f2a-0c3d-4e8f-9a6b-1c2d3e4f5a6b";
    static string Host = Environment.GetEnvironmentVariable("LB_PHOTON_HOST") ?? "ns.photonengine.io";
    static readonly List<RealtimeClient> All = new();
    static readonly List<Cb> Cbs = new();

    static void Pump(Func<bool> done, string what, int ms = 15000)
    {
        var sw = Stopwatch.StartNew();
        while (!done())
        {
            foreach (var c in All) c.Service();
            if (sw.ElapsedMilliseconds > ms) throw new Exception("timed out waiting for " + what);
            Thread.Sleep(5);
        }
    }

    static void Check(bool ok, string what) { if (!ok) throw new Exception("check failed: " + what); Console.WriteLine("ok: " + what); }

    static (RealtimeClient, Cb) Connect(string name, string user, SerializationProtocol proto, AuthModeOption auth, ConnectionProtocol transport = ConnectionProtocol.Udp)
    {
        var c = new RealtimeClient(transport);
        c.SerializationProtocol = proto;
        c.AuthValues = new AuthenticationValues(user);
        c.NickName = name;
        c.RealtimePeer.SocketImplementationConfig[ConnectionProtocol.WebSocket] = typeof(PhotonClientWebSocket);
        c.RealtimePeer.SocketImplementationConfig[ConnectionProtocol.WebSocketSecure] = typeof(PhotonClientWebSocket);
        var cb = new Cb { Name = name };
        c.AddCallbackTarget(cb);
        All.Add(c);
        Cbs.Add(cb);
        var s = new AppSettings
        {
            AppIdRealtime = App,
            AppVersion = "1.0",
            FixedRegion = "eu",
            Server = Host,
            Protocol = transport,
            AuthMode = auth,
            UseNameServer = true,
            EnableProtocolFallback = false,
            NetworkLogging = LogLevel.Info,
            ClientLogging = LogLevel.Info,
        };
        Check(c.ConnectUsingSettings(s), $"{name} starts connecting to {Host} ({proto}, {auth}, {transport})");
        Pump(() => cb.Master || cb.Disc != null, name + " master");
        Check(cb.Master, $"{name} reached the master server");
        return (c, cb);
    }

    static int Main()
    {
        try
        {
            Log.Init(Log.LogOutputOption.Console);

            // Client A: GpBinaryV18, Auth, UDP -> NameServer -> Master -> CreateRoom with custom + lobby props.
            var (a, ca) = Connect("A", "alice", SerializationProtocol.GpBinaryV18, AuthModeOption.Auth);
            var opts = new RoomOptions
            {
                MaxPlayers = 4,
                PublishUserId = true,
                CustomRoomProperties = new PhotonHashtable { { "map", "forest" } },
                CustomRoomPropertiesForLobby = new[] { "map" }
            };
            Check(a.OpCreateRoom(new EnterRoomArgs { RoomName = "pproom", RoomOptions = opts }), "A sends CreateRoom");
            Pump(() => ca.Joined || ca.Failed != null, "A in room");
            Check(ca.Joined && a.LocalPlayer.ActorNumber == 1 && a.LocalPlayer.IsMasterClient, "A created pproom as actor 1, master client");

            // Client B: GpBinaryV18, AuthOnce, UDP -> JoinLobby, verify room list, JoinRandomRoom by property.
            var (b, cbb) = Connect("B", "bob", SerializationProtocol.GpBinaryV18, AuthModeOption.AuthOnce);
            Check(b.OpJoinLobby(TypedLobby.Default), "B sends JoinLobby");
            Pump(() => cbb.Rooms.Exists(r => r.Name == "pproom"), "pproom in B's room list");
            var info = cbb.Rooms.Find(r => r.Name == "pproom");
            Check(info.PlayerCount == 1 && info.MaxPlayers == 4 && (string)info.CustomProperties["map"] == "forest", "lobby shows pproom 1/4 with map=forest");
            Check(b.OpJoinRandomRoom(new JoinRandomRoomArgs { ExpectedCustomRoomProperties = new PhotonHashtable { { "map", "forest" } } }), "B sends JoinRandomRoom");
            Pump(() => cbb.Joined || cbb.Failed != null, "B in room");
            Check(cbb.Joined && b.CurrentRoom.Name == "pproom" && b.CurrentRoom.PlayerCount == 2, "B joined pproom by random match");
            Check(b.CurrentRoom.GetPlayer(1)?.UserId == "alice" && b.CurrentRoom.GetPlayer(1)?.NickName == "A", "B sees A's user id and nickname");
            Pump(() => ca.Entered != null, "A sees B enter");

            // Reliable, fragmented (5000-byte), and unreliable events.
            Check(b.OpRaiseEvent(1, new object[] { "hello", 42, new float[] { 1.5f, 2.5f } }, RaiseEventArgs.Default, SendOptions.SendReliable), "B raises event 1");
            Pump(() => ca.Events.Exists(e => e.Code == 1), "A gets event 1");
            var e1 = ca.Events.Find(e => e.Code == 1); var d1 = (object[])e1.CustomData;
            Check(e1.Sender == 2 && (string)d1[0] == "hello" && (int)d1[1] == 42, "event 1 arrives from actor 2 with its data");
            var big = new byte[5000]; new Random(1).NextBytes(big);
            a.OpRaiseEvent(2, big, RaiseEventArgs.Default, SendOptions.SendReliable);
            Pump(() => cbb.Events.Exists(e => e.Code == 2), "B gets big event 2");
            Check(((byte[])cbb.Events.Find(e => e.Code == 2).CustomData).AsSpan().SequenceEqual(big), "5000-byte event arrives intact (fragmented)");
            a.OpRaiseEvent(3, 7, RaiseEventArgs.Default, SendOptions.SendUnreliable);
            Pump(() => cbb.Events.Exists(e => e.Code == 3), "B gets unreliable event 3");

            // Room and player custom properties.
            a.CurrentRoom.SetCustomProperties(new PhotonHashtable { { "round", 2 } });
            Pump(() => cbb.RoomChanged != null && cbb.RoomChanged.ContainsKey("round"), "B sees room property");
            Check((int)b.CurrentRoom.CustomProperties["round"] == 2, "room property round=2 reaches B");
            b.LocalPlayer.SetCustomProperties(new PhotonHashtable { { "score", 5 } });
            Pump(() => ca.PlayerChanged != null && ca.PlayerChanged.ContainsKey("score"), "A sees B's player property");

            // Cached event delivered to late joiner.
            a.OpRaiseEvent(5, "cached", new RaiseEventArgs { CachingOption = EventCaching.AddToRoomCache }, SendOptions.SendReliable);
            Pump(() => cbb.Events.Exists(e => e.Code == 5), "B gets event 5");

            // Client C: TCP transport joins the same room and receives cached + live events.
            var (c, cc) = Connect("C", "carol", SerializationProtocol.GpBinaryV18, AuthModeOption.Auth, ConnectionProtocol.Tcp);
            Check(c.OpJoinRoom(new EnterRoomArgs { RoomName = "pproom" }), "C (TCP) sends JoinRoom");
            Pump(() => cc.Joined || cc.Failed != null, "C in room");
            Check(cc.Joined && c.CurrentRoom.PlayerCount == 3, "C joined pproom over TCP");
            Pump(() => cc.Events.Exists(e => e.Code == 5), "C gets the cached event");
            Check((string)cc.Events.Find(e => e.Code == 5).CustomData == "cached", "late joiner C gets the cached event");
            b.OpRaiseEvent(6, "over tcp", RaiseEventArgs.Default, SendOptions.SendReliable);
            Pump(() => cc.Events.Exists(e => e.Code == 6), "C gets event 6 over TCP");

            // Client A leaves -> B becomes master client (frees a slot in 4-player pproom).
            Check(a.OpLeaveRoom(false), "A leaves");
            Pump(() => cbb.LeftPlayer != null && cc.LeftPlayer != null && cbb.NewMaster != null, "B and C see A leave");
            Check(b.LocalPlayer.IsMasterClient && cbb.NewMaster.ActorNumber == 2, "B became master client");

            // Client D: WebSocket (plain ws://) joins the same room and exchanges events.
            var (d, cd) = Connect("D", "dave", SerializationProtocol.GpBinaryV18, AuthModeOption.Auth, ConnectionProtocol.WebSocket);
            Check(d.OpJoinRoom(new EnterRoomArgs { RoomName = "pproom" }), "D (WebSocket) sends JoinRoom");
            Pump(() => cd.Joined || cd.Failed != null, "D in room");
            Check(cd.Joined && d.CurrentRoom.PlayerCount == 3, "D joined pproom over WebSocket");
            b.OpRaiseEvent(7, "over websocket", RaiseEventArgs.Default, SendOptions.SendReliable);
            Pump(() => cd.Events.Exists(e => e.Code == 7), "D gets event 7 over WebSocket");
            d.OpRaiseEvent(8, new byte[3000], RaiseEventArgs.Default, SendOptions.SendReliable);
            Pump(() => cc.Events.Exists(e => e.Code == 8), "C (TCP) gets D's 3000-byte event");

            // Client E: WebSocketSecure (wss://) with AuthOnce joins pproom and exchanges events.
            var (ew, cew) = Connect("E", "erin", SerializationProtocol.GpBinaryV18, AuthModeOption.AuthOnce, ConnectionProtocol.WebSocketSecure);
            Check(ew.OpJoinRoom(new EnterRoomArgs { RoomName = "pproom" }), "E (WSS) sends JoinRoom");
            Pump(() => cew.Joined || cew.Failed != null, "E in room");
            Check(cew.Joined && ew.CurrentRoom.PlayerCount == 4, "E joined pproom over WSS");
            b.OpRaiseEvent(9, "over wss", RaiseEventArgs.Default, SendOptions.SendReliable);
            Pump(() => cew.Events.Exists(e => e.Code == 9), "E gets event 9 over WSS");

            // Client F: AuthOnceWss (Realtime v5's default: WSS NameServer -> UDP Master/Game).
            var (f, cf) = Connect("F", "fay", SerializationProtocol.GpBinaryV18, AuthModeOption.AuthOnceWss, ConnectionProtocol.Udp);
            Check(f.OpCreateRoom(new EnterRoomArgs { RoomName = "wssauthroom", RoomOptions = new RoomOptions { MaxPlayers = 2 } }), "F (AuthOnceWss) creates wssauthroom");
            Pump(() => cf.Joined || cf.Failed != null, "F in wssauthroom");
            Check(cf.Joined && f.CurrentRoom.Name == "wssauthroom", "F created wssauthroom via AuthOnceWss");

            // SQL lobby filter match.
            var sql = new TypedLobby("sqlarena", LobbyType.SqlLobby);
            var (g, cg) = Connect("G", "gil", SerializationProtocol.GpBinaryV18, AuthModeOption.Auth);
            var gopts = new RoomOptions
            {
                MaxPlayers = 4,
                CustomRoomProperties = new PhotonHashtable { { "C0", 5 }, { "C1", "Map2" } },
                CustomRoomPropertiesForLobby = new[] { "C0", "C1" }
            };
            Check(g.OpCreateRoom(new EnterRoomArgs { RoomName = "sqlroom", RoomOptions = gopts, Lobby = sql }), "G creates sqlroom in an SQL lobby");
            Pump(() => cg.Joined || cg.Failed != null, "G in sqlroom");
            var (h, ch) = Connect("H", "hal", SerializationProtocol.GpBinaryV18, AuthModeOption.Auth);
            Check(h.OpJoinRandomRoom(new JoinRandomRoomArgs { Lobby = sql, SqlLobbyFilter = "C0 BETWEEN 1 AND 10 AND C1 = 'Map3'" }), "H asks for C1 = 'Map3'");
            Pump(() => ch.Joined || ch.Failed != null, "H's first random join answered");
            Check(!ch.Joined && ch.Failed != null, "no room passes C1 = 'Map3'");
            ch.Failed = null;
            Pump(() => h.IsConnectedAndReady && h.Server == ServerConnection.MasterServer, "H back on the master server");
            Check(h.OpJoinRandomRoom(new JoinRandomRoomArgs { Lobby = sql, SqlLobbyFilter = "C0 BETWEEN 1 AND 10 AND C1 LIKE 'map%'" }), "H asks for C0 in 1..10 and any map");
            Pump(() => ch.Joined || ch.Failed != null, "H in a room");
            Check(ch.Joined && h.CurrentRoom.Name == "sqlroom", "H joined sqlroom through the SQL filter");

            // PlayerTtl disconnect & ReconnectAndRejoin as the same actor.
            var (k, ck) = Connect("K", "kim", SerializationProtocol.GpBinaryV18, AuthModeOption.AuthOnce);
            Check(k.OpCreateRoom(new EnterRoomArgs { RoomName = "ttlroom", RoomOptions = new RoomOptions { MaxPlayers = 2, PlayerTtl = 60000, PublishUserId = true } }), "K creates ttlroom with a PlayerTtl");
            Pump(() => ck.Joined || ck.Failed != null, "K in ttlroom");
            var (l, cl) = Connect("L", "lee", SerializationProtocol.GpBinaryV18, AuthModeOption.AuthOnce);
            Check(l.OpJoinRoom(new EnterRoomArgs { RoomName = "ttlroom" }), "L sends JoinRoom");
            Pump(() => cl.Joined || cl.Failed != null, "L in ttlroom");
            int lNr = l.LocalPlayer.ActorNumber;
            l.Disconnect();
            Pump(() => ck.LeftPlayer != null, "K sees L go");
            Check(ck.LeftPlayer.ActorNumber == lNr && ck.LeftPlayer.IsInactive && k.CurrentRoom.PlayerCount == 2, "L is inactive, still in the room");
            Pump(() => cl.Disc != null, "L disconnected");
            cl.Joined = false; cl.Disc = null; ck.Entered = null;
            Check(l.ReconnectAndRejoin(), "L reconnects and rejoins");
            Pump(() => cl.Joined || cl.Failed != null, "L back in ttlroom");
            Check(cl.Joined && l.LocalPlayer.ActorNumber == lNr, "L rejoined as the same actor");
            Pump(() => ck.Entered != null, "K sees L return");
            Check(!ck.Entered.IsInactive, "L is active again for K");

            foreach (var x in All) x.Disconnect();
            Pump(() => Cbs.TrueForAll(x => x.Disc != null), "disconnects", 5000);

            Console.WriteLine("PHOTON_V5_TEST_OK");
            return 0;
        }
        catch (Exception ex)
        {
            Console.WriteLine("PHOTON_V5_TEST_FAIL " + ex);
            return 1;
        }
    }
}
