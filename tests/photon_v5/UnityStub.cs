namespace UnityEngine
{
    // The few Unity types Photon Realtime v5's Unity build touches outside a game
    // (logging, custom-type registration, ConnectionHandler's lifecycle), so it runs
    // in a plain .NET test host. Compiled as both UnityEngine and UnityEngine.CoreModule.
    // Test only.
    public static class Debug
    {
        public static void Log(object m) => System.Console.WriteLine("[photon-v5] " + m);
        public static void LogWarning(object m) => System.Console.WriteLine("[photon-v5 warn] " + m);
        public static void LogError(object m) => System.Console.WriteLine("[photon-v5 error] " + m);
    }
    public struct Vector2 { public float x, y; }
    public struct Vector3 { public float x, y, z; }
    public struct Quaternion { public float x, y, z, w; public static Quaternion identity => new Quaternion { w = 1 }; }

    public enum RuntimeInitializeLoadType
    {
        AfterSceneLoad = 0,
        BeforeSceneLoad = 1,
        AfterAssembliesLoaded = 2,
        BeforeSplashScreen = 3,
        SubsystemRegistration = 4,
    }

    [System.AttributeUsage(System.AttributeTargets.Method, AllowMultiple = false)]
    public class RuntimeInitializeOnLoadMethodAttribute : System.Attribute
    {
        public RuntimeInitializeLoadType loadType { get; }
        public RuntimeInitializeOnLoadMethodAttribute() => loadType = RuntimeInitializeLoadType.AfterSceneLoad;
        public RuntimeInitializeOnLoadMethodAttribute(RuntimeInitializeLoadType loadType) => this.loadType = loadType;
    }

    public class Object
    {
        public static void DontDestroyOnLoad(Object o) { }
        public static void Destroy(Object o) { }
        public static bool operator ==(Object x, Object y) => ReferenceEquals(x, y);
        public static bool operator !=(Object x, Object y) => !ReferenceEquals(x, y);
        public static implicit operator bool(Object exists) => !ReferenceEquals(exists, null);
        public override bool Equals(object other) => ReferenceEquals(this, other);
        public override int GetHashCode() => base.GetHashCode();
    }
    public class Component : Object { public GameObject gameObject => new GameObject("stub"); }
    public class Behaviour : Component { public bool enabled = true; public bool isActiveAndEnabled => enabled; }
    public class YieldInstruction { }
    public sealed class Coroutine : YieldInstruction { }
    public sealed class WaitForSeconds : YieldInstruction { public WaitForSeconds(float s) { } }
    public class MonoBehaviour : Behaviour { public Coroutine StartCoroutine(System.Collections.IEnumerator e) => new Coroutine(); }
    public sealed class GameObject : Object
    {
        public bool activeInHierarchy => true;
        public bool activeSelf => true;
        public GameObject(string name) { }
        public T AddComponent<T>() where T : Component, new() => new T();
    }
    public enum NetworkReachability { NotReachable, ReachableViaCarrierDataNetwork, ReachableViaLocalAreaNetwork }
    public static class Application
    {
        public static bool isPlaying => true;
        public static NetworkReachability internetReachability => NetworkReachability.ReachableViaLocalAreaNetwork;
    }
}
