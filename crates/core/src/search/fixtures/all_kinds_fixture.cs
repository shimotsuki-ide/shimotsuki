using System;
using System.Collections.Generic;

namespace Shimotsuki.Search
{
    public interface IGreeter
    {
        string Greet(string name);
    }

    public enum Color
    {
        Red,
        Green,
        Blue,
    }

    public struct Point
    {
        public int X;
        public int Y;
    }

    public record Person(string FirstName, string LastName)
    {
        public string FullName => $"{FirstName} {LastName}";
    }

    public class Container<T>
    {
        private readonly List<T> items = new List<T>();
        public int Count;
        protected string label = "default";

        public class Nested
        {
            public void Describe()
            {
            }
        }

        public interface IInner
        {
        }

        public string Name { get; set; }

        public IGreeter Greet(string name)
        {
            return null;
        }
    }
}
