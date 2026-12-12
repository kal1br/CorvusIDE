<?php

declare(strict_types=1);

final class Greeter
{
    /**
     * Return a friendly greeting for the given name.
     */
    public function greet(string $name): string
    {
        return sprintf('Hello, %s!', trim($name));
    }
}
