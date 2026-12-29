// A line comment of the C# sample.
using System;

namespace Demo
{
    /// <summary>A documentation comment.</summary>
    public class Sample
    {
        private const int Limit = 42;
        private string Name = "hello";
        private bool Enabled = true;

        public int Compute(int value)
        {
            return value + Limit;
        }
    }
}
